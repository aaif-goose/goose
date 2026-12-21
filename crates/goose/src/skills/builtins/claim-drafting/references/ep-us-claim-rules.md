# EP, US, DE & PCT Claim Drafting Rules

> Reference for `claim-drafting`. Last verified: `2026-12-21` (`freshness_window: 180d`). Flag any jurisdiction fee or Guidelines item marked `[review]` for attorney confirmation.

## 1. EPO & PCT Claim Rules (EPC & EPO Guidelines)

| Rule | Requirement & Practical Drafting Guidance |
| :--- | :--- |
| **Art. 84 EPC** (Clarity, Conciseness, Support) | Claims must be clear from their wording alone (Guidelines F-IV, 4). Avoid unexplained relative terms (`thin`, `high`, `substantially`, `about`) unless explicitly defined in the description. Avoid *result-to-be-achieved* functional wording unless the technical effect cannot be defined structurally without unduly restricting scope (F-IV, 4.10). Every essential feature needed to solve the technical problem must appear in the independent claim (F-IV, 4.5). |
| **Rule 43(1) EPC** (Two-Part Form) | Use `"characterized in that"` / `"dadurch gekennzeichnet, dass"` where appropriate and a single closest prior-art document is established. Retain **one-part form** (with a brief note for the examiner) when two-part form would distort a synergistic combination or obscure the claim's technical structure (Guidelines F-IV, 2.3). |
| **Rule 43(2) EPC** (Independent Claim Limit) | Maximum **one independent claim per category** (product, process, apparatus, use), unless one of three narrow exceptions applies: **(a)** a plurality of interrelated products (e.g., plug & socket, transmitter & receiver), **(b)** different uses of a product or apparatus, or **(c)** alternative solutions to a particular problem where it is inappropriate to cover them in a single claim. |
| **Rule 43(7) EPC** (Reference Signs) | Insert reference numerals in parentheses matching the drawings (e.g., `valve housing (14)`). Reference signs aid intelligibility and do not limit the claim. |
| **Claim Fee Thresholds** (R. 45 / R. 162 EPC) | Claims **1–15** carry no extra claims fee; heavy surcharges apply for claims **16–50** and **51+**. **Multiple dependencies** (including multiple-on-multiple) are freely permitted at the EPO — use them to pack rich fallback combinations within <= 15 claims! |
| **CII / Software Claims** (Guidelines F-IV, 3.9) | Standard quartet (all sharing the same technical features): (1) *Method* claim; (2) *Apparatus / Data-processing system* comprising means/processor configured to carry out the method of claim 1; (3) *Computer program* comprising instructions which, when executed by a computer, cause the computer to carry out the method of claim 1; (4) *Computer-readable storage medium* storing said computer program. Anchor the **technical effect** in Claim 1 (Comvik). |
| **Art. 123(2) Pre-Engineering** | Mirror claim phrasing verbatim in the Summary / Detailed Description as fallback "clauses" (or explicit optional statements) so later prosecution amendments avoid intermediate-generalization traps. |

---

## 2. USPTO Claim Rules (35 U.S.C., 37 CFR & MPEP)

| Rule | Requirement & Practical Drafting Guidance |
| :--- | :--- |
| **35 U.S.C. §112(b)** (Definiteness; MPEP 2173) | Strict antecedent basis (`"a sensor"` first mention → `"the sensor"` thereafter; never rely on an alternative branch for antecedent basis). One single grammatical sentence per claim. Clearly define any relative terms or terms of degree in the specification with objective criteria or numeric tolerances. |
| **35 U.S.C. §112(f)** (Means-Plus-Function; MPEP 2181) | Triggered by `"means for"` / `"step for"` AND by **nonce words** (`module for`, `unit for`, `mechanism for`, `element for`, `device for`, `system for`) reciting function without sufficient structure (*Williamson v. Citrix*). **Avoid** unless §112(f) scope is intentionally sought AND the specification discloses explicit corresponding structure (and a concrete **algorithm** for software). Prefer concrete structural terms (`"a processor configured to..."`, `"a memory storing instructions..."`). |
| **35 U.S.C. §112(a)** (Written Description & Enablement) | Full-scope enablement for functional or genus claims (*Amgen v. Sanofi*; MPEP 2164). Ensure every claim element, numerical range, and negative limitation has clear specification support (MPEP 2163). |
| **37 CFR 1.75 & Claim Fees** | Base filing fee covers **3 independent / 20 total claims**. **Avoid multiple-dependent claims** in US filings: they incur a steep surcharge (37 CFR 1.16(j)) and **multiple-on-multiple** dependencies are statutorily barred (35 U.S.C. §112(e)). |
| **Reference Numerals** | **Omit** reference numerals in US claims unless specifically instructed by the attorney. |
| **Single-Actor / Divided Infringement** (*Akamai*) | Never split independent claim steps across two independent parties (e.g., `"sending by a user device..."` + `"processing by a remote server..."` in one method claim). Draft separate single-actor claims (one from server perspective, one from client/device perspective). |
| **35 U.S.C. §101 Eligibility Hygiene** (MPEP 2106) | For software, AI/ML, diagnostic, or business-adjacent claims: embed concrete technological improvements directly in the claim (specific data structures, hardware control, signal processing, memory/bandwidth/latency architectural improvements) rather than claiming abstract outcomes or generic `"using a processor"`. |

---

## 3. DE (DPMA / PatG) Quick Delta

- Closely mirrors EPO style: reference numerals in parentheses, clear single-sentence form, two-part form common when CPA is known, multiple dependencies allowed.
- **Claim fee threshold**: Base DPMA filing fee covers **10 claims** (extra fee per claim from claim 11 onward — check current PatKostG schedule `[review]`).

---

## 4. Patent Profanity Blacklist (Never Use in Claims, Spec or Arguments)

Using absolute or self-limiting language creates unintended prosecution disavowal, narrows claim construction, or triggers EPO Art. 84 "essential feature" objections:

- **Avoid**: `essential`, `critical`, `vital`, `key`, `necessary`, `must`, `requires`, `only`, `solely`, `exclusively`, `always`, `never`, `impossible`, `eliminates`, `solves all problems`, `superior`, `the invention` / `the present invention` (when describing an optional feature).
- **Prefer**: `in an embodiment`, `in some implementations`, `may`, `can`, `is configured to`, `the disclosed system`, `reduces`, `improves`, `mitigates`.

---

## 5. PCT Dual-Filing (EP + US) Harmonization Strategy

When drafting one **PCT** application destined for both **EP** and **US** national/regional phases:
1. Draft the initial PCT claim set with **<= 15 claims** (EP fee-safe) using **single dependencies** (or prepare an explicit US preliminary-amendment map converting multiple dependencies into single dependencies at US §371 entry).
2. Use **concrete structural nouns** (no §112(f) nonce words) AND include **reference numerals in parentheses** (easily stripped at US entry if desired).
3. Draft independent claims from a **single actor's perspective** (US *Akamai* safe) while keeping **one independent claim per category** (EPO Rule 43(2) safe) and embedding a **technical effect** in Claim 1 (both EPO Comvik and US §101 safe).
4. Mirror every claim and fallback combination in numbered specification clauses/paragraphs so both **EPO Art. 123(2)** and **US §112(a)** basis remain airtight.
