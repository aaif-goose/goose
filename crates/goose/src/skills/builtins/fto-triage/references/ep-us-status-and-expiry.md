# EP & US Legal Status, Territorial Reach & Expiry Hygiene

Reference guide for `fto-triage`. Never clear a commercial market on family office codes or a raw 20-year filing calculation alone.

## 1. European Patent (EP) Territorial Validation & Lapses

A European patent application is prosecuted centrally at the EPO, then splits at grant into a bundle of national rights (and/or a Unitary Patent).

1. **Family codes != national coverage:**
   - `get_patent_family` returns publishing **offices** (`EP`, `WO`, `US`, `DE`, `JP`). An `"EP"` entry tells you **nothing** about which contracting states remain in force.
2. **Read `designatedStates` and `extensionStates` from `get_legal_status` / `get_register_events`:**
   - Start with the designated contracting states (plus any extension/validation states such as BA, ME, MA, MD, TN, KH, GE).
   - **Subtract lapsed states carefully:** inspect `PG25` (lapsed in a contracting state) and `PGFP` (post-grant renewal fee non-payment / lapse) events. Each event carries a specific country `state` code.
   - Example: an EP patent with `designatedStates` including `DE, FR, GB` and a `PG25` lapse for `FR` still blocks in **DE** and **GB**, and does not block in **FR** (subject to national-register confirmation).
3. **The `AK` Event Caveat (CRITICAL):**
   - Summary `designatedStates` fields are populated from the latest readable `AK` (designated contracting states) event.
   - If the latest `AK` event lacks a machine-parseable state list, a summary parser may fall back to an **older, wider** `AK` list that still includes states the applicant later withdrew or never validated.
   - **Rule:** Always read the raw `AK` event rows via `get_register_events` before clearing **or** flagging a market based on a summary state list alone.
4. **National Register Limitation:**
   - Post-grant national renewals, national revocations, national limitations, and restoration petitions are administered by national patent offices, and EPO Register mirroring can lag or be incomplete.
   - **Rule:** Before relying on an apparent EP national lapse or non-validation to clear a launch market, flag **manual national-register verification** (e.g., DPMAregister for DE, INPI for FR, UKIPO for GB, Dutch/Swiss/Italian national registers).

## 2. Unitary Patent (UP) & Unified Patent Court (UPC)

For EP patents granted on or after **1 June 2023**:

- **Unitary Effect (`C0` / Register events):** check `search_register` and `get_register_events` for registration of Unitary Effect. A Unitary Patent provides single-right coverage across all participating EU member states that ratified the UPCA at the date of registration (currently 18 states including DE, FR, IT, NL, BE, SE, AT, DK, FI, PT, RO, etc. — check exact ratification cohort as of registration date; excludes non-EU states like GB, CH, TR, NO and non-participating EU states like ES, PL, HR).
- **UPC Opt-Out Status:** Classical EP bundles are subject to UPC jurisdiction by default during the transitional period unless opted out (Art. 83 UPCA). EPO OPS does **not** reliably mirror UPC opt-outs or opt-out withdrawals. Flag **UPC Registry verification** whenever a live EP patent poses enforcement or central-revocation risk.

## 3. Patent Term, Extensions & Revival Traps

Baseline statutory term (**20 years from earliest non-provisional / PCT filing date**) is only a starting estimate. Always flag these adjustments before concluding a patent is expired:

| Jurisdiction | Term Extension / Shortening Mechanism | FTO Hygiene Check |
| :--- | :--- | :--- |
| **EP / EU / UK / CH** | **Supplementary Protection Certificate (SPC)** | Up to **+5 years** (+6 months paediatric extension) for authorized medicinal and plant-protection products. Not reflected in raw 20-year calculation — check national registers for pharma/biotech/agrochem products. |
| **US** | **Patent Term Adjustment (PTA, 35 U.S.C. §154(b))** | Adds days for USPTO prosecution delay (printed on face of US patent / inspect register events & full text). Can add months or years beyond 20 years. |
| **US** | **Patent Term Extension (PTE, 35 U.S.C. §156)** | Up to **+5 years** (capped at 14 years post-FDA approval) for regulated drugs, biologics, and medical devices. |
| **US** | **Terminal Disclaimer (37 CFR §1.321)** | Can **shorten** term to match an earlier-expiring reference patent (and overrides PTA beyond the disclaimed date, though not PTE). Check file history/register before assuming PTA extends expiry. |
| **US** | **Maintenance Fee Grace & Revival (35 U.S.C. §41(b)–(c))** | Fees due at 3.5, 7.5, and 11.5 years (+ 6-month surcharge grace period). A patent expired for non-payment can be **revived** upon petition showing unintentional delay (creating intervening-rights nuances under §41(c)(2)). Never treat a recent non-payment lapse as permanently safe without counsel verification. |

## 4. Pending Applications, Divisionals & Continuations

1. **Pending published applications (`A1` / `A2`):**
   - Never drop a pending application simply because its published claims look narrow or differ slightly from the product — applicants routinely amend claims during prosecution to target commercial products.
   - Published applications also carry **provisional rights** (reasonable compensation / royalty back to publication upon grant with substantially identical claims under **EPC Art. 67** and **35 U.S.C. §154(d)**).
   - Keep all relevant pending applications on an active **Watchlist**.
2. **Hidden family continuations / divisionals:**
   - Even when an analyzed granted patent is narrowed, expired, or distinguished by one claim element, inspect `get_patent_family` and `get_register_events` for **live pending divisionals (Art. 76 EPC)** or **continuations / CIPs (35 U.S.C. §120)** claiming the same priority. A single live child application can re-open risk across the entire disclosed specification.

## 5. Status Triage Summary Table

| Observed Status | FTO Triage Action |
| :--- | :--- |
| Granted, in force in target market | **Keep** -> All-elements independent-claim triage |
| Published application, pending in target market | **Keep** -> Triage current claims + add to **Watchlist** (`claims may change`) |
| Granted EP, target state shows `PG25`/`PGFP` lapse | **Flag for national-register confirmation** before treating as cleared |
| US patent lapsed for maintenance fee (< 2 years ago) | **Flag revival risk (`[review]`)** — do not treat as permanently dead without counsel sign-off |
| Definitively withdrawn / refused / finally revoked / > 20 yrs + no SPC/PTA/PTE possible | **Drop** with exact tool-verified event and date recorded |
| Claims unavailable (`FULLTEXT_UNAVAILABLE`) or office missing API key | **Keep as Open Gap** — **NEVER drop or clear** |
