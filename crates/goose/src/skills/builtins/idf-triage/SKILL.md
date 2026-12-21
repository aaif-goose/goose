---
name: idf-triage
description: "First-pass Invention Disclosure Form (IDF) evaluation across six screens: urgent bar-date and public-disclosure risk (EP absolute novelty vs. US 1-year grace), novelty signals, Art. 52/§101 eligibility, detectability vs. trade secret, claimable features, and inventor gaps. Use when triaging a new invention disclosure."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Invention Disclosure Form (IDF) Triage

Perform a disciplined six-screen intake evaluation of a new Invention Disclosure Form (IDF) to help patent counsel decide whether to **PURSUE**, **INVESTIGATE**, or **DECLINE** patent protection — surfacing urgent public-disclosure bar dates at the very top of the memo.

## Intake & Confidentiality First

1. **Read the disclosure completely.** Use `read_pdf` or `read_docx` on local IDF files; verify every quoted passage with `find_passage` to emit clickable `patbeam://open` links, and check any attorney comments via `read_annotation`. State exact read coverage (`Read: pages 1–X of Y`).
2. **Protect unfiled confidentiality.** An IDF is strictly confidential, unfiled matter. Generalize distinctive proprietary terminology before running any external patent or literature query, and confirm with the attorney before any generic web search.
3. **Detect target jurisdictions.** Note whether the client intends EP/DE, US, PCT, or multi-jurisdiction filing. Never cross-contaminate EP/DE and US statutory rules.

---

## Screen 1 (URGENT — Top of Memo): Bar-Date & Public-Disclosure Screen

**Always place this screen at the very top of the triage memo** with a clear urgency banner (`RED — IMMEDIATE FILING RISK`, `AMBER — UPCOMING DISCLOSURE`, or `GREEN — NO KNOWN DISCLOSURE`).

Extract every past, pending, or planned external event from the IDF (conference papers, arXiv preprints, theses, GitHub/open-source commits, trade-show demos, customer pitches without NDA, beta deployments, commercial offers/sales, standards submissions):

- **EP / DE / PCT (EPC Art. 54(2), Art. 55; PatG §3):** **Strict absolute novelty — ZERO general grace period.** Any non-confidential disclosure anywhere in the world before the filing/priority date destroys novelty (only narrow 6-month exceptions exist for evident abuse or an officially recognized international exhibition under the Paris Convention).
  - If a public disclosure already occurred -> flag **EP/DE/CN/JP patentability likely barred** (`RED [review]`).
  - If a disclosure is scheduled (e.g., paper camera-ready, talk, launch) -> flag **hard pre-disclosure filing deadline** (`AMBER/RED`).
- **US (35 U.S.C. §102(b)(1)):** Conditional **1-year grace period** for inventor-originated public disclosures (and third-party disclosures following an inventor public disclosure). Even when US §102(b)(1) may remain open, explicitly warn that: (a) foreign absolute-novelty rights (EP/DE/CN/JP) are already lost on publication, (b) intervening independent third-party filings/disclosures create risk, and (c) on-sale / public-use bars under §102(a)(1) require immediate counsel review.
- **Missing disclosure dates:** If the IDF omits disclosure history, flag `AMBER — DISCLOSURE STATUS UNCONFIRMED` and place disclosure confirmation as Question #1 for the inventors.

---

## Screen 2: Rapid Novelty & Closest-Art Signals

Run a fast, confidentiality-safe pulse search to detect obvious knockouts or crowded art (not a full patentability opinion):

1. Check live offices via `patent_office_status`.
2. Distill 1–2 generalized discriminating technical concepts and probe `search_patents` (EPO OPS and/or USPTO ODP) plus keyless `search_npl` (OpenAlex) and `search_academic` (arXiv/Semantic Scholar).
3. Record any missing-key office as an explicit gap (never web-scrape around a missing key).
4. Summarize: (a) apparent closest art found (with publication numbers, dates, and read depth), (b) whether the core mechanism appears already known or crowded, and (c) what specific technical delta still distinguishes the IDF.

---

## Screen 3: Subject-Matter Eligibility Flags (Jurisdiction-Separated)

Evaluate software, AI/ML, diagnostic, biotech, or business-adjacent disclosures under each relevant regime separately:

- **EPO (Art. 52(2)/(3) EPC; Comvik T 641/00; G 1/19):**
  - Does the invention produce a **further technical effect** solving a concrete technical problem with technical means (e.g., control of physical hardware, signal/image processing, network/memory/crypto engineering, measurable reduction in latency/power via specific technical architecture)?
  - Flag `[review]` if the contribution rests purely on business rules, administrative schemes, mathematical algorithms without a specific technical application, presentation of information, or computer-implemented simulations lacking a technical effect (G 1/19).
  - Flag **Art. 53(c) EPC** if methods of surgery, therapy, or *in vivo* diagnosis practiced on the human or animal body appear (note: apparatus/device claims and substance/composition claims under Art. 54(4)/(5) remain available).
- **USPTO (35 U.S.C. §101; *Alice* / *Mayo* two-step; MPEP 2106):**
  - Flag judicial-exception risk (abstract ideas — mathematical concepts, mental processes, methods of organizing human activity; laws of nature; natural phenomena).
  - Identify concrete **Step 2A Prong Two / Step 2B** hooks present in the IDF (specific technological improvement to computer functionality, hardware integration, non-routine technical architecture) vs. missing technical detail.

---

## Screen 4: Detectability vs. Trade-Secret Alternative

Patent publication at 18 months teaches competitors the invention. Assess enforceability honestly:

- **High detectability:** visible in shipped hardware, teardown/reverse engineering, wire protocol, public standard, UI/API behavior, or measurable physical output -> favors patenting.
- **Low detectability:** internal cloud/server-side training recipe, proprietary manufacturing line parameter, or hidden internal tuning invisible in the final product -> explicitly flag **Trade Secret alternative** (or hybrid strategy: patent the detectable interface/output, retain back-end parameters as trade secrets) with `[review]`.

---

## Screen 5: Claimable Feature Inventory

Extract only features actually supported in the IDF (pin-cited with `patbeam://open` links or paragraph IDs):

| Category | Feature (IDF Anchor) | Role (Independent / Dependent Fallback) | Detectability | Notes / Gaps |
| :--- | :--- | :--- | :--- | :--- |
| Apparatus / System | ... | Independent candidate | High / Med / Low | ... |
| Method / Process | ... | Independent or Dependent | High / Med / Low | ... |
| Fallback / Parameter | ... | Dependent rung | High / Med / Low | Range/data needed? |

---

## Screen 6: Inventor Gap Questions

List concise, numbered questions the attorney should put to the inventors before drafting:
1. **Bar-date & disclosure confirmation** (if any event is unclear or unstated).
2. **Sufficiency / enablement gaps (Art. 83 EPC / 35 U.S.C. §112(a)):** missing operating ranges, concrete architectures, training/calibration details, or experimental proof of the claimed technical effect.
3. **Design-around & alternative embodiments:** how could a competitor achieve the same result without the specific disclosed step or material?
4. **Inventorship, third-party IP & funding flags:** external collaborators, university/grant obligations, open-source dependencies, or employer/ArbNErfG (DE Employee Inventions Act) notification timing `[review]`.

---

## Triage Verdict & Deliverable Format

Deliver the memo directly in your reply (and optionally generate a new `.docx` via `write_docx` only if asked; never overwrite an existing `.docx`):

1. **URGENT Bar-Date & Public-Disclosure Banner** (Screen 1 — always first).
2. **Triage Recommendation:** exactly one of:
   - **`PURSUE`** — No fatal bar identified, plausible technical delta, workable eligibility and detectability posture (specify recommended next step: provisional/priority filing, EP/DE/US drafting, or targeted prior-art search).
   - **`INVESTIGATE`** — Promising technical core, but decision depends on resolving specific inventor gaps, disclosure timing, eligibility hooks, or a deeper `prior-art-search`.
   - **`DECLINE` (or `TRADE SECRET`)** — Apparent knockout art, fatal bar date across target markets, non-technical/ineligible core with no technical hook, or undetectable internal know-how better held as a trade secret.
3. **Screens 2–6 Summary Tables & Inventor Questions.**
4. **Disclaimer:** preliminary analytical triage for qualified patent counsel review — not a patentability determination or legal advice.

## What This Skill Does Not Do

- **Never concludes "patentable"** — a triage screen identifies risks, signals, and claimable hooks, not formal patentability.
- Does **not** replace a comprehensive multi-track `prior-art-search` or formal patentability opinion.
- Does **not** determine legal inventorship, ownership/assignment rights, or statutory ArbNErfG compensation/deadlines.
- Does **not** compute binding docket deadlines or silently apply US 1-year grace-period rules to EP/DE/PCT filings.
- Does **not** invent undisclosed embodiments, experimental results, or technical effects absent from the IDF.
