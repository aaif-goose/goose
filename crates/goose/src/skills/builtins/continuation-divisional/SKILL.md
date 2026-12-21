---
name: continuation-divisional
description: "Mine an existing patent specification and file wrapper for Art. 76(1) EPC divisional or 35 U.S.C. §120/§121 continuation claim opportunities. Identifies unclaimed embodiments, competitor-targeted angles, and broadened fallbacks, each backed by verbatim original-filing basis and co-pendency checks."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Continuation & Divisional Claim Mining

Systematic mining of an existing patent application and prosecution file wrapper to identify high-value **EPO divisional (Art. 76(1) / Rule 36 EPC)**, **USPTO continuation / divisional (35 U.S.C. §120 / §121)**, or **DE divisional (§39 PatG)** claim strategies — every proposed feature backed by verbatim original-filing basis.

## Governing Statutory Anchors (Verify Against Live Register)

- **EPO Divisional (Art. 76(1), Rule 36 EPC)**:
  - **Pending requirement**: Must be filed while the earlier European application is still **pending** (i.e., before the date of mention of grant in the European Patent Bulletin, or before a refusal/withdrawal takes legal effect; see G 1/09).
  - **Strict basis**: Subject-matter may not extend beyond the earlier application **as filed** (Art. 76(1) gold standard). For 2nd/3rd-generation divisionals, subject-matter must be directly and unambiguously supported by **every ancestor in the chain** back to the root filing (G 1/05, G 1/06).
  - **Double patenting (G 4/19)**: Claims directed to the **same subject-matter** as a granted parent European patent are prohibited.
- **USPTO Continuation / Divisional (35 U.S.C. §120, §121; 37 CFR 1.78; MPEP 201.06–201.08)**:
  - **Co-pendency**: Must be filed **before** the patenting, abandonment, or termination of proceedings on the parent application, with specific benefit claim (37 CFR 1.78).
  - **Continuation (§120)**: Same disclosure; pursue broader, narrower, or competitor-targeted claims. Watch **obviousness-type double patenting (OTDP)** — a terminal disclaimer ties common ownership and caps term to the earlier-expiring patent (and watch PTA erosion `[review]`).
  - **Divisional (§121)**: Claims to a non-elected invention subject to a formal **restriction requirement** in the parent. Carries the **§121 OTDP safe harbor** *only* if strict **consonance** with the restriction line is maintained!
  - **CIP warning**: Continuation-in-part applications add new matter; effective filing date is evaluated **claim-by-claim**, so newly supported claims lose the parent's priority date and risk self-collision with the published parent!
- **DE Divisional (§39 PatG)**: Verify statutory co-pendency / procedural windows directly against the DPMA register `[review]`.

---

## Pass 1 — Co-Pendency, Ancestor Chain & File-Wrapper Audit

1. **Read annotations & core dossier**: Call `read_annotation` first if prompted from an annotation. Read the **original application as filed** (and root application for multi-generation chains), currently pending/allowed/granted claims, and key office actions / restriction requirements via `read_pdf` / `read_docx`. State exact read coverage (`Read: pages 1–48 of 48`).
2. **Check live legal status & family posture**: Query EPO OPS / USPTO ODP tools (where available) for publication dates, grant/issue status, and sibling family members.
3. **Emit Mandatory Co-Pendency Verification Gate**:
   - Explicitly report the parent's apparent procedural posture (e.g., R. 71(3) issued, Notice of Allowance mailed, pending under Art. 94(3) / `CTNF`) AND state clearly: **"Co-pendency and filing deadlines MUST be verified directly against the official EPO/USPTO/DPMA register and firm docketing system before relying on any filing window."**
4. **Extract prosecution constraints**:
   - Catalog every limitation **added under examiner pressure**, every **cancelled or non-elected claim group** (EPO Art. 82 non-unity / US §121 restriction), and every **cited prior-art reference** from the parent file wrapper (so new claims do not collide head-on with already-cited art).

---

## Pass 2 — Specification Mining & 4-Track Opportunity Inventory

Mine the **as-filed** specification, claims, and figures systematically across four strategic tracks:

1. **Track 1 — Unclaimed & Non-Elected Embodiments**:
   - Distinct subsystems, sub-combinations, alternative architectures, materials, or algorithms disclosed in the specification/figures that were never claimed — plus any non-elected invention groups from an Art. 82 / §121 restriction (flag §121 safe-harbor consonance requirements!).
2. **Track 2 — Broadened / Stripped-Back Fallbacks**:
   - Parent independent claims stripped of narrow, non-essential limitations introduced during prosecution — **re-screened against the parent's cited prior art** to confirm a clean differentiating angle still exists.
3. **Track 3 — Alternative Categories & Single-Actor Angles**:
   - Missing statutory categories or value-chain actors (e.g., component/consumable, server-side vs. client-side method to eliminate US divided infringement, apparatus/system, computer program/CRM, or manufacturing process).
4. **Track 4 — Commercial / Competitor-Targeted Claims** *(only when the attorney provides competitor product docs, standards, or commercial targets)*:
   - Map disclosed original features onto commercial/standard architectures while strictly obeying **Art. 76(1) / §112(a)** basis — zero hindsight stretching or intermediate generalization!

For **every** candidate opportunity:
- Verify verbatim original-filing support via `find_passage` (attaching clickable `patbeam://open?...` links for local PDFs);
- Flag **intermediate-generalization risk** (`[review]`), **double-patenting risk** (EPO G 4/19 / US OTDP & §121 consonance), and **parent prior-art clearance** (citing exact D1/D2 hurdles).

---

## Pass 3 — Confirmation Gate & Verbatim-Basis Claim Drafting

Present the prioritized **Opportunity Portfolio Table**:
- Columns: `Opp ID` | `Track` | `Proposed Independent Scope (Summary)` | `Commercial / Strategic Rationale` | `Verbatim Original Basis (+ patbeam://open)` | `Prior-Art & Double-Patenting Check [review]`.

> **Confirmation Gate**: Ask the attorney which 1–3 opportunities to develop into full claim sets (and confirm target jurisdiction formatting, claim budget, and whether to preserve US §121 consonance) before drafting full claims or writing `.docx` files.

Once confirmed:
1. **Draft the selected continuation / divisional claim set(s)** (independent + dependent fallback ladder) adhering to the target jurisdiction's formatting rules (reference numerals & <= 15 claims for EP; single dependencies, single-actor framing, no unintended §112(f) triggers for US).
2. **Attach a full Verbatim Basis Table** mapping **every** drafted claim limitation to exact as-filed paragraphs, claims, and figures (with clickable `patbeam://open?...` links for local PDFs). For complex spec-mined claims, recommend running `amendment-basis-audit`.
3. **Deliver clean files & optional View**:
   - Use `write_docx` for a brand-new continuation/divisional claim set `.docx`, or `read_docx` + `propose_docx_changes` if revising an existing draft `.docx` (**never** overwrite an existing `.docx`).
   - Offer an interactive **Continuation Opportunity & Basis View** (`create_app` / `iterate_app`) with clickable `patbeam://open?...` links when comparing multiple candidate tracks.

---

## Self-Validation Checklist

- [ ] Co-pendency / pending-parent status is explicitly flagged as requiring live official-register and docket verification.
- [ ] Every proposed claim feature traces verbatim to the **as-filed** specification/claims/figures (and all ancestors for multi-generation EPO divisionals), verified via `find_passage` for local PDFs.
- [ ] Every candidate opportunity was cross-checked against parent cited prior art AND double-patenting rules (EPO G 4/19 / US OTDP & §121 consonance).
- [ ] Intermediate-generalization and ancestor-chain risks are over-flagged inline with `[review]`.
- [ ] Existing `.docx` files were never overwritten (staged via `propose_docx_changes` only).

## What This Skill Does Not Do

- **Does not advise on or guarantee statutory filing deadlines or co-pendency windows** without independent official-register and docket verification by counsel.
- **Does not provide formal patentability, double-patenting, or infringement opinions** or file continuation/divisional applications.
- **Does not invent undisclosed embodiments** or stretch original disclosure beyond Art. 76(1) EPC / 35 U.S.C. §112(a) boundaries to match a competitor product.
- **Does not overwrite existing `.docx` files** or draft full claim sets for unconfirmed tracks without attorney sign-off.

---

End substantive memos with:
- **One question I'd ask that isn't in my checklist:** *(surface the sharpest commercial target, §121 consonance trap, G 4/19 double-patenting boundary, or ancestor-chain basis gap; omit if none).*
- **Next steps:** *(e.g., confirm which opportunity track(s) to draft, run `amendment-basis-audit` on spec-mined features, export claims via `write_docx`, or build an interactive Portfolio View).*
