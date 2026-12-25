---
name: invalidity-analysis
description: "Structured patent invalidity attack and fallback-claim stress test for EPO opposition, UPC/DE nullity, and USPTO IPR/PGR. For the owner of an opposed patent, use opposition-defence. Use when decomposing claims, applying EPC G 1/24 or US claim construction, running examiner-baseline and targeted prior-art searches, or charting Art. 54/56/123(2)/83/84 and §§102/103/112 attacks."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Invalidity Analysis & Fallback-Claim Stress Test

Build a structured, forum-aware invalidity analysis against a target patent — covering claim construction, examiner-baseline retrieval, multi-office + NPL prior-art searching, independent-claim attacks, dependent-claim Fallback Ladder coverage, and non-prior-art grounds.

> **Reference guide:** Load `invalidity-analysis/references/fallback-and-combination-rules.md` via `load_skill` for Fallback Ladder construction (EN/DE/FR dependency trees), forum-specific Art. 56 PSA / §103 *KSR* and non-prior-art rules, and the iterative Search Round / Round Report protocol.

## Step 1: Target Patent, Critical Date & Forum Posture

1. **Retrieve the target dossier.** Call `get_claims`, `get_description`, `get_fulltext`, `get_patent_family`, `get_legal_status`, `get_register_events`, and `get_patent_image` (for key figures). For local PDFs/file wrappers, read with `read_pdf`, verify every cited quote with `find_passage` (`patbeam://open?...`), and inspect any attorney notes via `read_annotation`. Preserve exact publication kind codes (`B1`/`B2` vs `A1`).
2. **Establish the effective / critical date per claim.**
   - Extract filing date and all priority dates.
   - **Priority-chain check:** if priority is potentially defective for specific claims (EPC Art. 87–89 / G 2/98 strict "same invention" test; 35 U.S.C. §119/120 §112(a) support), flag `[review — priority attack]` — a broken priority opens intervening prior art (including the proprietor's own intervening publications!).
3. **Confirm forum and available grounds (never cross-contaminate):**
   - **EPO Opposition (Art. 99 EPC):** 9-month post-grant window; grounds strictly limited to **Art. 100(a)** (Art. 52–57: eligibility, novelty, inventive step), **Art. 100(b)** (Art. 83 insufficiency), and **Art. 100(c)** (Art. 123(2)/76(1) added matter). **Art. 84 clarity is NOT an opposition ground against granted claims** (only against post-grant amendments per **G 3/14**).
   - **UPC Revocation / DE Nullity (§21/§81 PatG):** Art. 65 UPCA / Art. 138 EPC grounds (no 9-month cap; check UPC opt-out status).
   - **USPTO IPR (35 U.S.C. §311(b)):** strictly limited to **§§102 and 103** based **only on patents and printed publications** (no §101, §112, or prior public-use/on-sale art).
   - **USPTO PGR (§321, within 9 months of grant) / District Court:** broader grounds including §§101, 102, 103, 112(a)/(b), and non-documentary prior art.

*Done when:* Target claims, critical date(s), priority-check flags, and forum ground boundaries are confirmed.

## Step 2: Claim Decomposition, Fallback Ladder & Claim Construction

Load `invalidity-analysis/references/fallback-and-combination-rules.md`.

1. **Decompose every challenged independent claim** verbatim into numbered elements (`[1a]`, `[1b]`, ...) preserving transition phrases, qualifiers, and units.
2. **Build the complete Fallback Ladder** walking every dependent claim (plus high-risk description fallbacks `d1`, `d2` that the proprietor could introduce via auxiliary requests or motion to amend). A chart that stops at claim 1 fails as soon as the proprietor retreats to a dependent claim.
3. **Apply the correct claim-construction standard:**
   - **EPO (G 1/24, June 2025):** The claims are the starting point and basis for assessing patentability, and **the description and drawings shall always be consulted to interpret the claims** — not only when a claim appears ambiguous. Flag any tension between literal claim breadth and description definitions with `[review]`.
   - **USPTO:** Use ***Phillips*** ordinary-and-customary meaning (in light of specification and prosecution history) for **IPR, PGR, and District Court** (37 CFR §42.100(b)). Use **Broadest Reasonable Interpretation (BRI)** only for ex parte reexamination or pending examination. Never conflate BRI and *Phillips*.

*Done when:* Every challenged independent claim is parsed, the Fallback Ladder lists every dependent rung, and disputed claim terms are flagged under the forum's construction standard.

## Step 3: Examiner Baseline & Targeted Prior-Art Search

1. **Pull the prosecution record first:** call `examiner_baseline` and `get_citations` on the target patent (and check live office keys via `patent_office_status`).
   - Tag every reference **`of record`** (cited during prosecution/search across the family) vs. **`NEW`**. This distinction is critical for USPTO §325(d) (*Advanced Bionics*) discretionary-denial risk and EPO opposition strategy.
2. **Search beyond prosecution art:**
   - Run targeted queries in `search_patents` (EPO OPS + USPTO ODP), `search_npl` (OpenAlex), and `search_academic` (arXiv/Semantic Scholar), anchored on the discriminating independent features AND the hardest dependent-claim rungs.
   - Run a dedicated **earlier-filed / later-published novelty track** (omitting the upper publication-date cap, then filtering for effective filing date < critical date) for **Art. 54(3) EPC** (EP/Euro-PCT, novelty only!) and **35 U.S.C. §102(a)(2)** (or pre-AIA §102(e) where all claims have an effective filing date before 2013-03-16).
   - Log missing-key offices or outages as explicit gaps — never web-scrape around a missing key.
3. **Read full text before charting:** retrieve `get_claims`, `get_description`, `get_fulltext`, and `get_patent_image` for every candidate reference. Record read depth (`full text read` vs. `abstract/biblio only`).

*Done when:* Examiner baseline is captured, live offices + NPL are searched with logged queries, and shortlisted references are full-text verified.

## Step 4: Construct Primary, Combination & Non-Prior-Art Attacks

Keep every statutory ground strictly separated:

1. **Single-Reference Novelty / Anticipation (`X`):**
   - Art. 54(2)/(3) EPC (strict direct-and-unambiguous disclosure; no mosaicking) or 35 U.S.C. §102 (every limitation disclosed expressly or inherently in one reference).
2. **Inventive Step / Obviousness Combinations (`Y`):**
   - **EPO (Art. 56 EPC — Problem-Solution Approach):** (a) Closest Prior Art (CPA), (b) verbatim distinguishing feature(s), (c) proven technical effect, (d) objective technical problem (no pointer to solution), (e) could-would test with explicit motivation from secondary reference or common general knowledge (CGK). **Never use an Art. 54(3) document for Art. 56!**
   - **US (35 U.S.C. §103 — *Graham* / *KSR*):** primary + secondary mapping, articulated *KSR* rationale / motivation to combine, and reasonable expectation of success (flag secondary considerations / teaching-away risks with `[review]`).
3. **Non-Prior-Art Grounds (when permitted by the forum):**
   - **EPO Art. 100(c) / 123(2) & 76(1):** compare granted claims against application/parent as filed for unallowable intermediate generalizations or added matter (pair with `amendment-basis-audit` for deep verification).
   - **EPO Art. 100(b) / 83 or US §112(a):** undue burden / lack of enablement or written description across the full claimed scope.
   - **US §112(b) / EPO Art. 84 (on amendments only, G 3/14):** indefiniteness / lack of clarity.

## Step 5: Fallback Coverage Count, Deliverable & Round Report

1. **Deliver the structured analysis** in your reply (and offer `create_app` for an interactive Invalidity Claim Chart & Fallback Ladder View with clickable `patbeam://open` links):
   - Critical date(s), legal status, forum/grounds posture, and search gaps.
   - Claim-construction notes (flagging G 1/24 or *Phillips*/BRI tensions).
   - Element-by-element Invalidity Chart (verbatim quotes + pin-cites for every element; explicit combination rationale for every `Y` pair).
   - **Fallback Ladder Table** + objective coverage count line (`Claim 1: k of m elements disclosed; fallbacks: x of y covered (p partly); not covered: ...`) — **never invent arbitrary numeric "invalidity strength" scores**.
   - Ranked reference list (marking `NEW` vs. `of record`) + non-prior-art ground summary + reproducible Search Rounds log.
2. **End with a Round Report** (format in `invalidity-analysis/references/fallback-and-combination-rules.md`) listing stable open-point IDs (`rung-3`, `element-1.2`, `date-...`, `search-...`) with recommended next searches, then wait for counsel's steer before running Round 1+.

## What This Skill Does Not Do

- Does **not** render a formal legal invalidity opinion or predict tribunal/court outcomes with arbitrary numerical probability scores.
- Does **not** evaluate litigation standing, IPR time bars (§315(b)), real-party-in-interest/privy issues, *Fintiv* discretionary denial, or statutory estoppel (§315(e)).
- Does **not** rely on an Art. 54(3) EPC document for Art. 56 inventive step or raise Art. 84 clarity against unamended granted EP claims in opposition (G 3/14).
- Does **not** fabricate citations, claim text, or priority dates, or treat unsearched/missing-key offices as clear of invalidating art.
- Does **not** overwrite existing `.docx` files in the matter folder.
