---
name: amendment-basis-audit
description: "Audit proposed patent claim amendments for Art. 123(2) EPC, Art. 76(1) divisional, Art. 123(3) post-grant, and 35 U.S.C. §112(a) added-matter, written-description, and intermediate-generalization risks. Maps every delta verbatim to as-filed passages with patbeam://open links and [review] flags."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Amendment Basis & Added-Matter Audit

Strict, atomic verification of proposed claim amendments against the **original application as filed** (and ancestor filings for divisionals/continuations) under **Art. 123(2) / Art. 76(1) / Art. 123(3) EPC**, **§38 PatG**, and **35 U.S.C. §112(a) / §132**.

> **Core rule — Prefer the recoverable error**: Under-flagging added matter or an intermediate generalization is a one-way trap (especially post-grant under EPO's inescapable Art. 123(2)/123(3) trap). Over-flag every borderline shift inline with `[review]` so the attorney resolves it in seconds.

## Reference Module (Load Before Pass 2)

Always load the statutory trap checklist before auditing deltas:
- `load_skill(name: "amendment-basis-audit/references/added-matter-checklist.md")` — EPO gold standard (G 2/10), intermediate generalization (H-V, 3.2.1), embodiment & multi-list combination rules, feature deletion, range/endpoint re-combination, G 1/03 & G 2/10 disclaimers, drawing-only features, Art. 123(3) inescapable trap, and US §112(a) / DE §38 deltas.

---

## Pass 1 — Lock Baseline Filings & Extract Atomic Deltas

1. **Read attorney annotations first**: If invoked from `[annotation <id> in <doc>, p. <page>]`, call `read_annotation` first.
2. **Verify authoritative baseline documents**:
   - Read the **application as filed** (A1 / original PCT / original filing specification, claims, and figures) using `read_pdf` or `read_docx`.
   - **Divisional / continuation chain check**: For Art. 76(1) EPC divisionals (including 2nd/3rd generation) or 35 U.S.C. §120 continuations, confirm you have the **earlier/root application as filed** — every generation in the chain must independently support the amended claim.
   - **Baseline integrity warning**: If only a granted `B1` or later-amended text is in the matter folder (and not the as-filed `A1`/original filing), STOP or flag `[review — ORIGINAL FILING NOT VERIFIED]` prominently before auditing; never treat a post-amendment description as original-filing basis.
   - If post-grant (EPO opposition / limitation / central revocation), also lock the **granted claims (`B1`)** to run Art. 123(3) EPC scope-broadening checks.
   - State exact read coverage (`Read: pages 1–42 of 42`).
3. **Decompose every proposed edit into atomic deltas**:
   - Compare the proposed claims against the baseline claims and assign each individual edit a unique ID (`D1`, `D2`, ...): `ADD`, `MODIFY`, `DELETE`, `REASSIGN DEPENDENCY`, `RANGE CHANGE`, or `DISCLAIMER`.
   - **Never bundle multiple phrase changes into a single row** — subtle intermediate generalizations hide inside bundled edits.

---

## Pass 2 — Verbatim Basis Search & 7-Trap Audit

Load `amendment-basis-audit/references/added-matter-checklist.md`, then test every atomic delta (`D1..Dn`) sequentially:

1. **Run the word-for-word check first (when it applies)**:
   - If the amended claims are a `.docx` with tracked changes in the matter folder, call `check_basis` on it before any manual search. It uses only the file that the attorney marked as filed, and returns each tracked addition and deletion with exact places and ready `patbeam://open?...` links.
   - `same-words` means **identical wording only**. It is never a `SUPPORTED` verdict on its own: run Traps 2–7 on the surrounding passage, and treat every part in `also_in_sentence` as a possible omitted partner feature (Trap 2).
   - `different-context` and `not-found` mean "no exact wording", not "no basis": search for implicit support, other wording and drawings yourself. `chosen_by_attorney` is the attorney's own basis: test it, never silently replace it.
   - Report `pages_without_text` as unread coverage, and `later_claims_note` when it is present: claims filed later are not a basis. If no file is marked as filed or the file changed, tell the attorney what to do; never pick the baseline for them. Without tracked changes, continue with the manual search.
2. **Locate verbatim support**:
   - Search the as-filed claims, description, and drawings for exact phrasing and technical context.
   - For local matter PDFs, verify every quoted passage via `find_passage` and emit its clickable `patbeam://open?...` link. Never paraphrase as if verbatim.
   - Distinguish **literal support** from **implicit/synonym support** — flag any terminology shift (`connected` → `coupled`, omitted adjective, singular ↔ plural, `comprising` → `consisting of`) with `[review]`.
3. **Run the 7 Added-Matter Traps** (strict jurisdiction discipline — never apply looser US written-description latitude to an EP audit!):
   - **Trap 1 — Literal / Implicit Disclosure Gap**: Is the exact subject-matter directly and unambiguously derivable (EPO gold standard) / clearly possessed by the inventor (US §112(a))?
   - **Trap 2 — Intermediate Generalization**: Was the added feature lifted from a specific embodiment/example without structurally or functionally linked partner features (EPO Guidelines H-V, 3.2.1)? Inspect the full surrounding paragraph(s) and figure, not just the matching sentence!
   - **Trap 3 — Unallowable Combination / Two-List Selection**: Does the amendment combine features from distinct embodiments or select from two or more independent lists without an explicit pointer?
   - **Trap 4 — Feature Deletion / Broadening**: Does deleting or replacing a feature pass the full gold standard (and if post-grant, Art. 123(3) EPC)?
   - **Trap 5 — Ranges & Endpoints**: Are newly bounded ranges built only from disclosed range endpoints, or cherry-picked from isolated example values?
   - **Trap 6 — Disclaimers**: Undisclosed disclaimer (G 1/03 & G 1/16 strict triggers only) vs. disclosed disclaimer (G 2/10 remaining subject-matter test) vs. US negative-limitation basis.
   - **Trap 7 — Drawing-Only Features**: If basis relies solely on figures, is the feature unmistakably derivable without reading unstated proportions or schematic artifacts?
4. **Assign a clear verdict per delta**:
   - `SUPPORTED` — Verbatim or unambiguously supported with no structural coupling omitted.
   - `BORDERLINE [review]` — Plausible basis, but terminology shift, weak pointer, or potential coupling requires attorney judgment.
   - `HIGH RISK — ADDED MATTER` — Missing basis, clear intermediate generalization, unlinked embodiment merge, or Art. 123(3) broadening.

---

## Pass 3 — Basis Table, Safer Redrafts & Staged Edits

1. **Emit the Rule 137(4) EPC / §112(a) Verbatim Basis Table**:
   - Columns: `Delta ID` | `Claim` | `Proposed Change` | `Verbatim As-Filed Basis (+ patbeam://open)` | `Trap Check & Context` | `Verdict`.
2. **Provide Safer Redraft Options for Every Risky Delta**:
   - For every `BORDERLINE [review]` or `HIGH RISK` delta, propose 1–2 concrete remediations (e.g., incorporating the structurally linked feature from the same embodiment, reverting to verbatim original wording, or moving the bolder scope into a separate request/auxiliary request) — each with its own verified verbatim support.
3. **Stage approved edits safely**:
   - **Wait for attorney confirmation** before modifying any claim document.
   - Once confirmed, read paragraph IDs/hashes with `read_docx` and stage native Word tracked changes via `propose_docx_changes` (**never** overwrite an existing `.docx`). Use `write_docx` only for a brand-new standalone basis memo.
   - For large multi-claim amendments (10+ deltas), offer an interactive **Basis Audit View** (`create_app` / `iterate_app`) with clickable `patbeam://open?...` verification cells.

---

## Self-Validation Checklist

- [ ] Verified that the baseline text is the true **as-filed** application (and all ancestor filings for Art. 76(1) / §120).
- [ ] Every single proposed word addition, deletion, dependency change, and range change has its own atomic delta row.
- [ ] Surrounding paragraphs of every spec-sourced feature were inspected for linked embodiment features (intermediate generalization check).
- [ ] Every local PDF citation was verified with `find_passage` and carries a clickable `patbeam://open?...` link.
- [ ] No `check_basis` result was reported as a legal verdict; every `same-words` row was tested for omitted partner features.
- [ ] Borderline terminology shifts and omissions are over-flagged with `[review]` rather than silently cleared.
- [ ] Post-grant Art. 123(3) check was run whenever granted claims are being amended.

## What This Skill Does Not Do

- **Does not approve or certify amendments for filing** or waive qualified patent attorney sign-off.
- **Does not substitute a later-amended specification or `B1` patent** for the original application as filed without flagging the gap.
- **Does not apply US §112(a) written-description flexibility** to clear an EPO Art. 123(2) or Art. 76(1) check.
- **Does not overwrite existing `.docx` files** or apply redrafts without attorney confirmation.

---

End substantive audits with:
- **One question I'd ask that isn't in my checklist:** *(surface the trickiest hidden coupling, ancestor-chain gap, or post-grant Art. 123(2)/123(3) trap; omit if none).*
- **Next steps:** *(e.g., confirm safer redraft wording, stage tracked changes via `propose_docx_changes`, or build an interactive Basis Audit View).*
