---
name: office-action-response
description: "Analyze and draft responses to EPO (EESR, Art. 94(3), Summons), USPTO (Non-Final, Final, Advisory), and DE (DPMA) office actions. Deconstructs rejections, verifies cited prior art and claim basis, offers complete response packages with alternatives to choose from, and stages Word tracked changes via propose_docx_changes."
metadata:
  last_verified: "2026-12-25"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Office Action Response

Structured, attorney-supervised workflow for analyzing official communications from the **EPO**, **USPTO**, and **DE (DPMA)**, testing examiner citations against the actual prior art, checking amendment basis, and preparing response drafts and staged Word tracked changes.

## Reference Modules (Load On Demand)

Load only the references matching the detected jurisdiction and procedural posture before running Pass 2, and the response packages before Pass 3:

- **EPO / DE / Euro-PCT substantive tests** (Art. 52/Comvik, 54, 56 PSA, 83, 84, 123(2), R. 43, R. 137(4)/(5), G 1/19, G 1/23, G 1/24, PatG deltas):
  `load_skill(name: "office-action-response/references/epo-legal-tests.md")`
- **USPTO substantive tests** (§101 *Alice/Mayo* + MPEP 2106, §102, §103 *Graham*/*KSR*/MPEP 2141/2143, §112(a)/(b)/(f), MPEP 2111 BRI, *Festo*, 37 CFR 1.56/1.104/1.111):
  `load_skill(name: "office-action-response/references/uspto-legal-tests.md")`
- **Action types, posture & deadlines** (EPO Nov 2023 10-day rule abolition, R. 126(2)/131, USPTO 37 CFR 1.134/1.136 extensions, AFCP 2.0 closure Dec 2024, DPMA posture):
  `load_skill(name: "office-action-response/references/deadlines-and-actions.md")`

- **Response packages** (which packages fit each office and posture, alternatives, strength, extras):
  `load_skill(name: "office-action-response/references/response-packages.md")`

For heavy added-matter risk or multi-reference element mapping, also load `amendment-basis-audit` or `claim-chart`.

---

## Pass 1 — Intake, Jurisdiction Lock & Document Coverage

1. **Read annotations first**: If the prompt references `[annotation <id> in <doc>, p. <page>]`, call `read_annotation` immediately so attorney comments anchor the work.
2. **Lock jurisdiction & action type**: Identify office (EPO, USPTO, DE/DPMA, Euro-PCT) and action type (EESR, R. 161/162, Art. 94(3), R. 71(3), Summons R. 115; US `CTNF`, `CTFR`, `CTRS`, `CTEQ`, `CTAV`; DE `Prüfungsbescheid`). Never mix EP and US doctrine.
3. **Load matching references**: Load `deadlines-and-actions.md` plus `epo-legal-tests.md` or `uspto-legal-tests.md` as appropriate.
4. **Inventory & read the record**:
   - Read the office action, pending claims, application **as filed**, and cited prior art in the matter folder (`read_pdf`, `read_docx`).
   - For cited references not stored locally, retrieve claims, abstracts, descriptions, or family data via EPO OPS, USPTO ODP, or OpenAlex tools. If a reference's description cannot be retrieved, state explicitly that only claims/abstract were reviewed.
   - For large dossiers (>40 pages), state exact read coverage (`Read: pages 1–35 of 142`) and confirm which portions to prioritize.
5. **Compute response posture & critical dates**:
   - Determine effective filing / priority date per claim; check whether priority documents were actually inspected (if unread, flag `[review]`).
   - Screen every cited reference's publication/effective filing date against the critical date (Art. 54(2) vs. Art. 54(3); §102(a)(1) vs. §102(a)(2)/§102(d); `P` / `E` search categories). Label any date defense **"date issue for the attorney"** — never as a "complete answer".
   - State the response window from `deadlines-and-actions.md` with the mandatory caveat: *"Computed by the agent; attorney must confirm against the official communication and firm docketing system."*

---

## Pass 2 — Ground-by-Ground Analysis & Prior-Art Verification

Analyze **every** rejection and objection in the office action — do not skip formal, clarity, or dependent-claim rejections.

1. **Build the Rejection Ledger**: Group by statutory ground and affected claims (e.g., Art. 54 over D1; Art. 56 over D1+D2; Art. 84 clarity; §101 eligibility; §103 over Smith+Jones; §112(b) antecedent basis).
2. **Verify every examiner citation verbatim**:
   - Check the exact passage in the cited reference. For local PDFs, verify with `find_passage` and attach clickable `patbeam://open?...` links.
   - Test for: (a) misquoted or out-of-context teachings, (b) missing feature **arrangement** (individual elements scattered in unrelated embodiments), (c) unsupported inherency claims, (d) improper hindsight or missing motivation/could-would reasoning, and (e) claim-construction overreach (BRI vs. EPO G 1/24).
   - Never concede an examiner's characterization of prior art or claim scope unnecessarily.
3. **Apply the jurisdiction's exact legal test**:
   - **EPO**: Strict 5-step Problem-Solution Approach (CPA → distinguishing features → technical effect with spec citation → objective technical problem free of pointers → could-would); Comvik for mixed-type CII; G 1/24 claim interpretation; Art. 84 / R. 43 checks.
   - **USPTO**: *Graham* findings + named *KSR* rationale (MPEP 2143 A–G) + motivation/expectation of success/teaching away; *Alice/Mayo* Step 2A Prong 1/2 & Step 2B + *Berkheimer* for §101; MPEP 2111 BRI & §112(f) triggers; check examiner designation compliance (37 CFR 1.104(c)(2)) and counterpart family art for **37 CFR 1.56 IDS** gaps.
   - **DE (DPMA)**: PatG §§1–4, 34, 38 (noting BGH *Anlass/Veranlassung* framing for inventive step).
4. **Assess dependent claims**: Check whether examiner-indicated allowable subject-matter or unaddressed dependent limitations offer clean fallback paths.

---

## Pass 3 — Offer Response Packages (STOP BEFORE DRAFTING)

The attorney decides the strategy. Your job is to put complete, checked alternatives in front of them. Draft no response prose and change no Word document before they choose.

1. **Load the menu**: `load_skill(name: "office-action-response/references/response-packages.md")` for the packages that fit the office and the posture, the alternatives inside a package, and the extras.
2. **Build 2–4 packages** that lead to different results. Each package answers **every** objection of the Rejection Ledger, and says which protection remains, what it risks, and what you will draft.
3. **Add the choices that belong to the attorney** inside a package: which feature goes into claim 1, which wording, which line of argument, which order of auxiliary requests. Suggest one option for each choice.
4. **Pre-audit every candidate amendment**:
   - Find the verbatim **as-filed** basis with `find_passage` and pass its quote, place and `patbeam://open?...` link. If `find_passage` does not find the words, leave the link out. If there is no basis, leave the basis empty. Never fill the gap.
   - Name the risks: Art. 123(2) intermediate generalization, Rule 137(5) unsearched subject-matter, *Festo* / argument-based estoppel.
   - For complex or spec-sourced amendments, also run `amendment-basis-audit`.
5. **Show them** with `offer_response_packages`. PatBeam displays a chooser: a comparison of the packages by objection, the alternatives, the extras, and your recommendation. If the tool refuses the offer, correct what it names and call it again. If the tool is not available, write the same content in your reply: a comparison table (objections × packages), then the choices, then the recommendation.
6. **Stop.** Say in two or three sentences which package you recommend and why, and wait.

> **Confirmation Gate**: Go to Pass 4 only after the attorney chooses. Their message names the package, the option for each choice, the exact claim wording, the extras, and their own instructions. Their instructions win over the package. If they combine packages or give their own wording, check the basis of the new wording first and tell them the result.

---

## Pass 4 — Response Drafting, Staged `.docx` Edits & Optional View

Draft exactly the package that the attorney chose, with the wording of the options they chose. Do not add an amendment or a request that they did not choose. If you find a problem while you draft (for example a passage in D1 that defeats the argument), stop and tell them before you continue.

1. **Draft a complete response** addressing **every** ground of objection and rejection (37 CFR 1.111(b)–(c) / EPO Guidelines):
   - **EPO / DE**: Formalities & request summary → **Rule 137(4) Amendment & Verbatim Basis Table** (identifying every change and exact as-filed basis) → Claim interpretation (if disputed) → Novelty (Art. 54) → Inventive step (full 5-step PSA) → Clarity/formalities (Art. 84, R. 43) → Auxiliary Request(s) (if instructed) → Precautionary request for Oral Proceedings (Art. 116 EPC, if appropriate).
   - **USPTO**: Status of claims (marked-up claim listing per 37 CFR 1.121) → Remarks addressing every §112, §101, §102, §103 ground and objection in order → Interview summary (if held) → Conclusion & fee/extension boilerplate placeholder `[attorney to confirm]`.
2. **Stage Word edits safely**:
   - **Existing `.docx` claims or response template**: Read paragraph IDs and hashes with `read_docx`, then stage native Word tracked changes via `propose_docx_changes`. **Never** overwrite or fork an existing `.docx`.
   - **Brand-new response draft**: Create with `write_docx` only when no existing `.docx` is being edited.
3. **Optional Interactive View**: For multi-reference office actions (3+ cited references or multiple requests), offer to create a matter-scoped **Rejection & Feature Matrix View** (`create_app` / `iterate_app`) with clickable `patbeam://open?...` links on every cited passage.
4. **Optional PDF preflight**: If `darkline` is connected and the attorney is preparing a PDF submission, offer to run a formal PDF compliance check.

---

## Output Shape

- **Header Block**: Application/publication number (with kind code), jurisdiction, action type, mailing/document date, computed response window *(with non-system-of-record caveat)*, and exact document read coverage.
- **Rejection Ledger Table**: Ground | Claims | Cited Art & Examiner Pin-Cite | Verification Finding (`Confirmed / Mischaracterized / Gap / [review]`).
- **Substantive Analysis**: Organized by claim & statutory ground using the jurisdiction's exact legal test, with verified `patbeam://open?...` links.
- **Response Packages** (Pass 3, in the chooser) → **Full Draft Response + Basis Table + Staged `.docx` Summary** for the chosen package, and each extra that was chosen (Pass 4).
- **Brief Disclaimer**: Analytical work product for qualified patent counsel review only; not legal advice or a final filing.

## Self-Validation Checklist

Before delivering any pass, verify:
- [ ] Every ground, claim group, and formal objection in the office action is addressed (zero silent omissions).
- [ ] Jurisdiction doctrine is strictly segregated (no US *Alice*/§112(f)/BRI in EP/DE; no EPO PSA/R. 43 in US).
- [ ] Every local PDF quote was verified via `find_passage` and linked with `patbeam://open?...`.
- [ ] Every proposed amendment has verbatim as-filed support and `[review]` flags for intermediate generalization, R. 137(5), or *Festo* estoppel.
- [ ] No closed programs (AFCP 2.0) or repealed rules (EPO 10-day rule) were applied.
- [ ] Every package answers every objection, and no draft or tracked change was made before the attorney chose.
- [ ] Existing `.docx` files were edited solely via `propose_docx_changes`.

## What This Skill Does Not Do

- **Does not compute binding legal deadlines** or act as a docketing system of record; every date must be verified by the attorney against official records.
- **Does not provide legal advice, file documents, or sign submissions** before any patent office.
- **Does not overwrite existing `.docx` files** or silently apply unconfirmed claim amendments.
- **Does not fabricate prior-art passages, statutory citations, or examiner reasoning** when source files or office texts are missing.

---

End substantive memos with:
- **One question I'd ask that isn't in my checklist:** *(surface the single sharpest prosecution, commercial, or estoppel issue unique to this file; omit if none).*
- **Next steps:** *(e.g., choose a response package, run `amendment-basis-audit`, stage `.docx` tracked changes, or build an interactive Rejection Matrix View).*
