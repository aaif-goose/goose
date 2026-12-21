---
name: fto-triage
description: "Preliminary Freedom-to-Operate (FTO) clearance screen with mandatory non-opinion and 35 U.S.C. §284 willfulness/privilege warnings, recall-focused multi-office search, EP/US legal-status and expiry checks, and unread-claim gap tracking. Use when screening a product or technology for blocking third-party patents."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Freedom-to-Operate (FTO) Triage

Screen a product, feature set, or technology for potentially blocking third-party patent rights across target commercial jurisdictions, keeping recall high, territorial/expiry checks rigorous, and every unverified or unread claim visible as an open gap.

> **Reference guide:** Load `fto-triage/references/ep-us-status-and-expiry.md` via `load_skill` during Step 3 to verify EP `designatedStates` minus `PG25`/`PGFP` lapses, `AK` event caveats, Unitary Patent / UPC opt-out checks, SPC/PTA/PTE extensions, and national maintenance-fee limits.

## Mandatory Top-of-Output Warning Banner (NEVER Omit)

Place this exact warning block at the **very top** of every FTO triage output:

> **NOT AN FTO OPINION — PRELIMINARY TRIAGE SCREEN ONLY**
> This output is an automated preliminary screening aid for review by qualified patent counsel. It does **not** clear any product to manufacture, use, sell, offer, or import, and is **not** a legal Freedom-to-Operate or non-infringement opinion.
>
> **35 U.S.C. §284 Willfulness & Privilege Warning:** For any product with US commercial exposure, creating written infringement-risk conclusions ("reads on", "infringes", "high risk") outside attorney-client privilege and counsel supervision can create discoverable evidence of pre-suit knowledge relevant to enhanced damages (up to 3x under 35 U.S.C. §284, *Halo*). Confirm qualified patent counsel direction and privilege protocols before requesting or distributing written claim-to-product infringement conclusions.

If the prompt asks for written infringement conclusions on a US-exposed product without counsel context, deliver the warning and ask whether to proceed with neutral technical feature screening vs. counsel-directed claim-element triage.

---

## Step 1: Scope Product Features & Sales Jurisdictions

1. **Gather product specifics** from the prompt or local matter documents (`read_pdf` / `read_docx`, verified with `find_passage` for `patbeam://open` links; inspect any annotations with `read_annotation`).
2. **Confirm target jurisdictions** (manufacture, use, sale, offer, import — e.g., DE, FR, GB, EP/UP states, US) before searching. FTO rights are strictly territorial.
3. **Decompose key commercial features** into specific technical components, materials, process steps, and interfaces. List a broad synonym row per feature.
4. **Check live patent offices** via `patent_office_status`.

*Done when:* Product features, synonym rows, target jurisdictions, and active offices are confirmed.

## Step 2: Recall-Focused Search for Candidate Blocking Rights

FTO is a **recall** search — you cannot clear what a too-narrow query missed.

1. Call `get_search_syntax` if needed for `epo_ops`, `uspto`, or `epo_register`.
2. Build broad, feature-focused queries (prioritize OR-ed synonyms; avoid overly narrow CPC/keyword intersections). When hit counts are low (<10), broaden rather than narrow.
3. **Search all live offices:**
   - **EPO OPS (`search_patents`, `provider: "epo_ops"`):** probe with `range: "1-1"`, `details: false`, calibrate count, then page through candidate sets (remember results return newest first).
   - **USPTO ODP (`search_patents`, `provider: "uspto"`):** title/metadata Lucene search (not claim text — note this coverage limitation explicitly).
   - **Competitor / assignee sweep:** if key competitors are known, run assignee queries (`pa=...` / USPTO applicant filter) in addition to technology queries.
4. **A missing key never shrinks clearance scope.** If an office reports a missing or rejected key, complete every live office fully, record the unsearched office as a **Missing-Key Gap (NOT CLEARED)**, direct the user to PatBeam Settings -> Extensions -> PatBeam Patent Data, and never silently web-scrape around the gate.

*Done when:* Every feature has probed, logged queries across live offices, and any unsearched office is logged as an open gap.

## Step 3: Filter Live Status, Territorial Reach & Expiry

Load `fto-triage/references/ep-us-status-and-expiry.md` before filtering candidates.

For each candidate, inspect `get_legal_status`, `get_register_events`, and `get_patent_family` (plus `search_register` for EP procedural/UP details):

1. **Keep granted IN-FORCE patents AND PENDING published applications** covering any target jurisdiction:
   - Pending applications are live risks (claims may broaden before grant; published applications carry provisional rights under EPC Art. 67 and 35 U.S.C. §154(d)). Label them `pending — claims may change (watchlist)` and check their current published claims in Step 4.
   - Drop only candidates confirmed withdrawn, refused, deemed withdrawn, finally revoked, or definitively expired (after checking SPC/PTA/PTE and revival windows). Record the exact tool-verified reason for every dropped candidate.
2. **Verify true national coverage — never rely on `EP` family codes alone:**
   - `get_patent_family` lists publishing **offices**, not countries where an EP patent is validated.
   - Check `designatedStates` (and `extensionStates`) minus lapsed states from `PG25` / `PGFP` events, and inspect the underlying `AK` rows in `get_register_events` (see reference file for the `AK` wider-list caveat and Unitary Patent / national register verification checks).
3. **Check remaining term conservatively:** 20 years from filing is only a baseline estimate — flag SPC (EP/EU), PTA/PTE/Terminal Disclaimer (US), and live continuation/divisional family members (`get_patent_family`) that may outlive or broaden beyond the parent.

*Done when:* Each surviving candidate is confirmed in-force or pending in at least one target jurisdiction, and every dropped candidate has a documented tool-verified basis.

## Step 4: All-Elements Independent-Claim Triage

For every surviving candidate, retrieve its claims with `get_claims` (and `get_description` / `get_fulltext` / `get_patent_image` when claim terms require context):

1. **The Cardinal Rule — "An unread claim is never a cleared claim":**
   - If the local office's claims are unavailable, check `get_patent_family` for a readable sibling member. If you chart a sibling's claims, label it explicitly: **`member text, not the local office's claims`** — informative, never a clearance of the local right.
   - If no member claims are readable, carry the candidate forward as **`claims not readable here — OPEN GAP`**. Never drop or clear it.
2. **Check every independent claim (all categories: apparatus, method, system, CRM):**
   - Quote every claim element verbatim from the retrieved text (preserving kind codes `A1` vs `B1`/`B2`).
   - **Preliminary literal non-overlap** requires at least one concretely quoted claim limitation to be clearly absent from the product. Even then, flag **equivalents risk** (US Doctrine of Equivalents; EPC Art. 69 & Protocol / DE *Formstein*/*Schneidmesser*) with `[review]`.
   - Flag any candidate where all independent elements appear present, ambiguous, or dependent on claim construction as **`REQUIRES COUNSEL REVIEW`** (avoid conclusory "infringes" phrasing where privilege is unconfirmed).

*Done when:* Every independent claim of every live candidate is categorized as `Preliminary literal distinction identified [review]`, `Requires counsel review`, `Member text only — open gap`, or `Claims not readable here — open gap`.

## Step 5: Deliverable Structure

1. **Mandatory Non-Opinion & 35 U.S.C. §284 Privilege Warning Banner** (top of memo).
2. **Scope, Coverage & Open Gaps:** product summary, target jurisdictions, offices searched, **Missing-Key Gaps**, **Unread-Claim Gaps**, and **National-Register / UPC / SPC / PTA Verification Items**.
3. **Live Candidate Risk Register:** Patent/App number (with kind code), assignee, status (`in force` / `pending`), territorial reach (`designatedStates` minus lapses), estimated expiry (+ extension flags), and triage category.
4. **Element-by-Element Triage Notes:** verbatim independent-claim limitations mapped against product features (with `patbeam://open` links to local product docs) and explicit `[review]` flags.
5. **Pending Application & Family Watchlist** (pending apps, continuations, divisionals).
6. **Reproducible Query Log** (every query, provider, hit count, and dropped-candidate rationale).
7. **Optional Interactive View:** offer `create_app` for a filterable FTO Risk Register View with clickable `patbeam://open` product-spec citations.

## What This Skill Does Not Do

- **Never clears a product to launch** or advises that a product is "free to operate" / "non-infringing".
- **Never omits** the "NOT AN FTO OPINION" and 35 U.S.C. §284 willfulness/privilege warning banner.
- Does **not** treat an unread claim, sibling-only claim text, or missing-key office as cleared.
- Does **not** guarantee national post-grant renewal, revocation, UPC opt-out, or SPC/PTE status without national-register confirmation.
- Does **not** render formal invalidity opinions (use `invalidity-analysis` to assess validity of flagged patents under counsel supervision).
