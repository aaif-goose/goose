# Office Actions: Types, Procedural Posture & Deadlines

> Reference for `office-action-response`. Last verified: `2026-12-21` (`freshness_window: 180d`).
> **NOT A DOCKETING SYSTEM OF RECORD**: Every deadline computed from these rules is an assistive check only. Always output: *"Computed by the agent; attorney must confirm against the official communication and firm docketing system."*

---

## 1. EPO Actions, Posture & Deadlines

| Communication | Legal Basis | Procedural Posture & Available Actions |
| :--- | :--- | :--- |
| **European Search Report only** (no opinion read) | A1 / A3 publication | No substantive reply due from the report alone; obtain the accompanying Search Opinion (ESOP). |
| **Extended European Search Report (EESR)** | R. 62, R. 70a, R. 70(1)/(2) | Mandatory reply to negative ESOP within the R. 70(1)/(2) period (typically 6 months from mention of search report publication), alongside examination request / confirmation to proceed. **Failure = deemed withdrawn (R. 70a(3); Guidelines B-XI, 8).** |
| **Euro-PCT R. 161 / R. 162 Communication** | R. 161(1)/(2), R. 162 | **6-month non-extendable period** from notification. If EPO acted as ISA/SISA and issued a negative WO/IPER, reply under R. 161(1) is **mandatory** (deemed withdrawn if missed). Pay claims fees (R. 162) or reduce claims to <= 15. |
| **Communication under Art. 94(3) EPC** | Art. 94(3), R. 71(1)/(2) | Substantive examination office action. Reply with amendments (R. 137(4) basis required) and arguments; informal examiner consultation available (Guidelines C-VII, 2). |
| **Intention to Grant** | R. 71(3) EPC | **4-month non-extendable period**. Either approve *Druckexemplar* text, file claim translations & pay grant/printing fees, OR request reasoned amendments/corrections (triggers resumed exam or new R. 71(3)). Use `grant-review` for this communication. |
| **Summons to Oral Proceedings** | R. 115, R. 116 EPC | Written submissions and auxiliary requests must reach the EPO by the **Rule 116 final date** (typically 1–2 months before the hearing); late-filed requests risk non-admission under R. 116(1) / R. 137(3). |

### Critical EPO Deadline Rules
- **10-Day Rule ABOLISHED (effective 1 November 2023 — amended Rule 126(2) EPC)**: Notification is now deemed to occur on the **date printed on the document itself** — do **NOT** add 10 days.
  - *Safeguard*: Only if actual delivery occurred **more than 7 days** after the document date does the period extend by the number of days exceeding 7. Ask the attorney to confirm actual delivery date if late delivery is suspected.
- **Art. 94(3) Period & Extensions**: Normally **4 months** (sometimes 2 months for minor issues). Extension under **Rule 132(2)** is normally granted upon simple reasoned request up to **+2 months (6 months total)** (Guidelines E-VIII, 1.6.1); extensions beyond 6 months require exceptional reasons.
- **Period Calculation (Rule 131 EPC)** & **Remedies**:
  - Periods run from the day following notification; weekend/EPO-holiday expiry rolls to the next working day (R. 134(1)).
  - **Further Processing (Art. 121, R. 135)**: Standard cure for most missed examination periods within 2 months of the loss-of-rights notice (plus fee and omitted act). **Not available** for certain deadlines (e.g., priority, R. 116 final date, renewal fees). Verify eligibility `[review]`.
  - **Re-establishment of Rights (Art. 122)**: Strict *"all due care"* standard — last resort only.

---

## 2. USPTO Actions, Posture & Deadlines

| Action Type | IFW Code | Procedural Posture & Available Actions |
| :--- | :---: | :--- |
| **Non-Final Rejection** | `CTNF` | Reply with amendments and/or arguments (37 CFR 1.111); Examiner Interview (MPEP 713). |
| **Final Rejection** | `CTFR` | Narrow after-final amendment entry under **37 CFR 1.116** (cancel claims, place in better form for appeal, comply with formal requirements, or good & sufficient reasons); **RCE** (37 CFR 1.114); **Notice of Appeal** (37 CFR 41.31) + optional Pre-Appeal Brief Request; **Continuation/Divisional** (35 U.S.C. §120). Normally 1 after-final interview permitted (MPEP 713.09). |
| **Restriction / Election of Species** | `CTRS` | Elect invention/species with or without traverse (37 CFR 1.142–1.144). Traverse preserves right to petition (37 CFR 1.144) and clarifies §121 divisional consonance. |
| ***Ex parte Quayle*** | `CTEQ` | Prosecution on the merits is **closed**; formal corrections only (37 CFR 1.111 / MPEP 714.14). |
| **Advisory Action** | `CTAV` | Reports whether an after-final reply was entered or overcomes rejections. **Does NOT reset the 3-month SSP or 6-month statutory clock** (except 2-month rule below). |

### Critical USPTO Deadline & Program Rules
- **AFCP 2.0 IS CLOSED (effective 14 December 2024)**: The USPTO terminated the After Final Consideration Pilot 2.0 program and no longer accepts AFCP 2.0 requests. **Never propose AFCP 2.0.**
- **Shortened Statutory Period (SSP) & Extensions (37 CFR 1.134, 1.136(a))**:
  - Merits actions (`CTNF`, `CTFR`): normally **3-month SSP** from mailing/notification date.
  - Restriction (`CTRS`) & *Quayle* (`CTEQ`): normally **2-month SSP**.
  - Extensions of time under **37 CFR 1.136(a)** are available with escalating fees up to the **6-month statutory maximum** under **35 U.S.C. §133** (non-extendable — application goes abandoned if missed).
- **2-Month After-Final Incentive (MPEP 706.07(f))**: For a `CTFR`, if the first after-final reply is filed within **2 months** of the `CTFR` mailing date and the USPTO mails an Advisory Action (`CTAV`) after the 3-month SSP, extension fees run from the `CTAV` mailing date (still strictly capped at **6 months from the `CTFR` mailing date**). Always compute and report **all three dates** for a `CTFR`:
  1. 2-month early-reply target date;
  2. 3-month SSP (no extension fee);
  3. 6-month statutory drop-dead date.
- **Standard Date Format**:
  `"SSP <N> months from <mailing date>: <SSP date>; extendable under 37 CFR 1.136(a) up to 6-month statutory max: <6-month date>. Computed by the agent; attorney confirms against official notice and docket."`
- **Examiner Interviews (MPEP 713)**: Normally not granted before a first action on the merits except in continuing applications (MPEP 713.01–713.02). Use Automated Interview Request (AIR) or direct examiner contact per firm practice.

---

## 3. DE (DPMA) Actions, Posture & Deadlines

| Communication | Legal Basis | Procedural Posture & Deadlines |
| :--- | :--- | :--- |
| **Prüfungsbescheid** (Examination Communication) | §45 PatG | Examiner sets the response period in the notice (typically **4 to 8 months**). Reasoned extension requests (e.g., +2–4 months) are routinely considered; verify DPMA grant notice before assuming extension. |
| **Ladung zur Anhörung** (Summons to Hearing) | §46 PatG | Oral hearing before the examining section; file updated claim requests ahead of the set submission date. |
| **Zurückweisungsbeschluss** (Refusal Decision) | §48, §73 PatG | **1-month statutory appeal period** (*Beschwerde* to the Federal Patent Court, BPatG) from service (*Zustellung*) — non-extendable. |

- **Service Date (*Zustellung*)**: Check the electronic/postal service rule (VwZG / DPMAdirekt) shown on the official notice; never guess service dates `[review]`.
