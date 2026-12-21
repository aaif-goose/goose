# EPO & DE (DPMA) Office Action Legal Tests

> Reference for `office-action-response`. Last verified: `2026-12-21` (`freshness_window: 180d`). Treat any Guidelines or Enlarged Board point flagged `[review]` as an attorney verification item against the current EPO Guidelines edition.

## 1. EPO Search Report Categories (Guidelines B-X, 9.2)

A search report reflects the search division's preliminary view; it is not an examining division decision. When inferring objections solely from search categories (without reading the search opinion), write: *"Source: search report categories (search opinion not read)."*

| Category | Meaning | Required Analysis |
| :---: | :--- | :--- |
| **X** | Alone prejudices novelty or inventive step | Run **both** Art. 54 novelty and Art. 56 PSA; state which the text actually supports. |
| **Y** | Prejudices inventive step combined with another `Y` document | Run Art. 56 PSA on the combination; test motivation to combine. |
| **A** | Technological background / general state of the art | No objection; cite only for technical context or CPA framing. |
| **P** | Published between priority date and filing date | Date issue for the attorney — depends on priority validity for each claim (Art. 87–89). |
| **E** | Earlier-filed EP/PCT application published on or after filing/priority date | Potential **Art. 54(3)** prior art: novelty **only**, never inventive step (Art. 56 sentence 2). |
| **D** | Cited in the application itself | Check how the application characterizes it; avoid unnecessary concessions. |
| **L** | Cited for special reasons (e.g., priority doubt, publication date proof) | State the exact reason noted in the report. |
| **T** | Theory or principle underlying the invention | Background only. |

---

## 2. Effective Date, Priority & Prior-Art Qualification

- **Art. 54(2) EPC**: Everything made available to the public before the effective filing/priority date.
- **Art. 54(3) EPC**: Earlier-filed European applications (and Euro-PCT applications that validly entered the EP phase) published on or after the effective date. Counts for **novelty only** — never for Art. 56 inventive step.
- **Priority validity (Art. 87–89; G 2/98; G 1/15)**: A priority claim is valid for a claim only if the priority document directly and unambiguously discloses the "same invention" (G 2/98); partial priority applies to generic "OR"-claims (G 1/15). If the priority document was not read, state so explicitly and mark `[review]`.
- **Availability of marketed products (G 1/23)**: A product put on the market before the effective date is not excluded from the state of the art solely because its composition or internal structure cannot be reproduced; its analyzable/publicly available technical information forms part of Art. 54(2) prior art. Verify Guidelines integration `[review]`.

---

## 3. Claim Interpretation (Guidelines F-IV, 4 & G 1/24)

- **G 1/24 (2025)**: The claims are the starting point and the basis for assessing patentability under Art. 52–57 EPC. The description and drawings **shall always be consulted** to interpret the claims — not only when a claim term appears unclear or ambiguous.
- Do not read unrecited limitations from the description into an otherwise broad claim to manufacture novelty; instead, flag every disputed term, quote any explicit definition in the application verbatim, and mark `[review]` for the attorney.
- Check whether functional language ("configured to", "suitable for") actually restricts structure (Guidelines F-IV, 4.13).

---

## 4. Eligibility & Computer-Implemented Inventions (Art. 52(2)/(3), Comvik, G 1/19)

- **Two-hurdle approach**:
  1. **Art. 52(2)/(3) (any-hardware hurdle)**: A claim reciting any technical means (e.g., computer, processor, storage medium, signal) overcomes Art. 52 exclusion as a whole.
  2. **Art. 56 Comvik approach (T 641/00; Guidelines G-VII, 5.4)**: Only features contributing to the **technical character** of the invention support inventive step. Non-technical features (business methods, mathematical models per se, presentation of information) that make no technical contribution may appear in the formulation of the objective technical problem as a given constraint/requirement.
- **Simulations & Models (G 1/19)**: Computer-implemented simulations are evaluated under the same Comvik framework. Technical effect is not automatically established merely because the simulated system is physical; check for a **further technical effect** (e.g., direct link to physical reality via control/measurement, adaptation to computer architecture, or verified technical use of calculated numerical outputs).

---

## 5. Novelty (Art. 54 EPC; Guidelines G-VI)

- **Strict standard**: Every claimed feature **and their claimed arrangement** must be **directly and unambiguously derivable** from a single prior-art document, including implicit disclosure that is the *inevitable* consequence of carrying out the explicit teaching (probability is not enough).
- **Separate arrangement check**: Even if every element appears somewhere in D1, verify that D1 discloses them **in combination** rather than in unrelated embodiments.
- **Genus vs. species**: A generic disclosure does not take away the novelty of a specific species unless the species is explicitly individualized (or fails selection-invention criteria).

---

## 6. Inventive Step — Strict Problem-Solution Approach (Art. 56; Guidelines G-VII, 5)

Run one structured PSA block per independent claim:

1. **Closest Prior Art (CPA)**: Identify the single most promising springboard (same purpose/technical field, fewest structural/functional modifications) and explain why — or challenge the examiner's CPA choice if it belongs to a remote field or requires disproportionate reconstruction.
2. **Distinguishing Features**: List every feature of the claim not directly and unambiguously disclosed in the CPA.
3. **Technical Effect**: Identify the credible technical effect achieved by the distinguishing features over the CPA, citing verbatim support in the application as filed (or verifiable technical reasoning; watch **G 2/21** plausibility/reliance on post-published evidence if effect is challenged `[review]`).
4. **Objective Technical Problem (OTP)**: Formulate the problem without containing **pointers to the solution** (no hindsight). For mixed-type CII, integrate non-technical requirements under Comvik.
5. **Could-Would Test**: Ask whether the skilled person, starting from the CPA and facing the OTP, **would** (not merely *could*) have modified the CPA with common general knowledge or a secondary document (D2) to arrive at the claimed solution. Quote the exact pointer in D2 — or demonstrate why D2 teaches away, belongs to a non-analogous field, or breaks the CPA's operating principle.

---

## 7. Sufficiency, Clarity, Formalities & Amendments

- **Sufficiency (Art. 83; Guidelines F-III)**: Skilled person must be able to carry out the invention across the claimed scope without undue burden using the application as filed + common general knowledge.
- **Clarity & Support (Art. 84; Guidelines F-IV)**: Clear, concise, supported by description. Check antecedent basis, relative terms, result-to-be-achieved clauses, and essential features (F-IV, 4.5).
- **Rule 43 EPC**:
  - **R. 43(1)**: Two-part form ("characterized in that") where appropriate; argue one-part form if two-part distorts the claim or no single CPA fits.
  - **R. 43(2)**: Max one independent claim per category unless exceptions (a) interrelated products, (b) different uses, or (c) alternative solutions apply.
  - **R. 43(7)**: Reference signs in parentheses matching drawings.
- **Amendments**:
  - **Art. 123(2)**: Strict gold standard — directly and unambiguously derivable from the application **as filed**. Screen every spec-sourced limitation for **intermediate generalization** (Guidelines H-V, 3.2.1).
  - **Rule 137(4)**: Identify all amendments and indicate their exact basis in the application as filed (omission triggers a 1-month deficiency notice).
  - **Rule 137(5)**: Amended claims may not relate to **unsearched subject-matter** that does not combine with the originally claimed invention to form a single general inventive concept (Rule 137(5) sentence 1), nor to subject-matter excluded by an Art. 82 non-unity restriction where no additional search fee was paid (sentence 2).
  - **Art. 123(3)** (opposition/limitation only): Never broaden granted scope.

---

## 8. DE (DPMA / PatG) Substantive Deltas

When handling a German national office action (`Prüfungsbescheid` under §45 PatG), do not blindly copy EPO boilerplate:

- **Statutory mapping**: Eligibility §1(3)–(4) PatG; Novelty §3(1) PatG (earlier DE/EP-DE applications §3(2) PatG — novelty only); Inventive step §4 PatG; Disclosure/Clarity §34 PatG; Added matter §38 / §21(1) Nr. 4 PatG.
- **Inventive step (§4 PatG)**: The German Federal Court of Justice (BGH) does **not** require a rigid EPO-style single-CPA Problem-Solution Approach. Instead, it asks holistically whether the skilled person had a concrete **prompt/reason (*Anlass / Veranlassung*)** from the state of the art and common general knowledge to arrive at the claimed solution. Both PSA reasoning and *Anlass* arguments are persuasive — frame clearly around *Anlass*.
- **Added matter (§38 PatG)**: Aligned with the "unmittelbar und eindeutig" (direct and unambiguous) test, though BGH case law can be marginally more open to functional generalization than EPO Technical Boards; still flag any intermediate generalization `[review]`.
