# USPTO Office Action Legal Tests

> Reference for `office-action-response`. Last verified: `2026-12-21` (`freshness_window: 180d`). Verify current MPEP revision and Federal Circuit updates on any item flagged `[review]`.

## 1. Effective Filing Date & Prior-Art Qualification (AIA 35 U.S.C. §102)

First check whether the application is examined under **AIA** (effective filing date on or after 16 March 2013) or **pre-AIA** (flag pre-AIA explicitly — different statutory subsections apply!).

- **Effective Filing Date (EFD)**: Determined **claim-by-claim** based on the earliest priority/parent application that provides full §112(a) support for that claim. If priority documents were not read, state so explicitly.
- **§102(a)(1)**: Patents, printed publications, public use, on-sale, or otherwise available to the public **before** the EFD.
- **§102(a)(2)**: US patents, US published applications, and PCT publications designating the US that name another inventor and were **effectively filed** before the EFD (even if published later). Under **§102(d)**, the reference's effective filing date reaches back to its earliest priority application that describes the relied-upon subject-matter.
- **§102(b) Exceptions**:
  - **§102(b)(1)(A)/(B)**: 1-year grace period for disclosures by an inventor/joint inventor or derived therefrom, and intervening third-party disclosures after an inventor's public disclosure.
  - **§102(b)(2)(C)**: Common ownership or Joint Research Agreement (CREATE Act) exception for §102(a)(2) art (never applies to §102(a)(1)!).
- Label any priority or §102(b) exception analysis **"date issue for the attorney"** with the exact dates and gaps.

---

## 2. Claim Interpretation (MPEP 2111 & 35 U.S.C. §112(f))

- **Broadest Reasonable Interpretation (BRI) (MPEP 2111)**: Examiners give claim terms their broadest reasonable interpretation consistent with the specification as understood by a PHOSITA.
  - Check whether the examiner stretched a term beyond what is *reasonable* in light of the specification (BRI is not "broadest *possible*" interpretation).
  - Check for explicit **lexicography** or clear disavowal in the specification; quote verbatim.
- **Means-Plus-Function — 35 U.S.C. §112(f) (MPEP 2181)**:
  - Rebuttable presumption applies when a limitation recites "means for" / "step for" performing a function without reciting sufficient structure.
  - Nonce words ("module for", "unit for", "mechanism for", "element for", "device for") can also trigger §112(f) (*Williamson v. Citrix*).
  - If §112(f) applies, the specification **must** disclose corresponding structure (and for software, a specific **algorithm**) or the claim faces a **§112(b) indefiniteness** rejection.

---

## 3. Subject-Matter Eligibility (35 U.S.C. §101; *Alice/Mayo*; MPEP 2106)

Analyze §101 rejections strictly along the USPTO's revised eligibility steps (MPEP 2106.03–2106.05):

1. **Step 1**: Does the claim fall within a statutory category (process, machine, manufacture, composition of matter)?
2. **Step 2A — Prong 1 (Judicial Exception)**: Does the claim recite a judicial exception — abstract idea (strictly limited to 3 enumerated groupings: *mathematical concepts*, *certain methods of organizing human activity*, *mental processes*), law of nature, or natural phenomenon? Challenge examiner characterizations that over-generalize technical claims into mental processes or abstract groupings.
3. **Step 2A — Prong 2 (Integration into a Practical Application — MPEP 2106.04(d))**: Even if an exception is recited, do additional elements integrate it into a practical application? Key pathways:
   - Concrete **improvement to computer functionality or another technology** reflected in the claim and specification (MPEP 2106.05(a));
   - Effecting a particular treatment/prophylaxis or transformation of a particular article;
   - Applying the exception with a particular machine/hardware constraint.
   *(Note: Step 2A Prong 2 does **not** evaluate whether additional elements are well-understood, routine, or conventional!)*
4. **Step 2B (Inventive Concept — MPEP 2106.05)**: Does the claim recite "significantly more" — i.e., an element or ordered combination beyond well-understood, routine, conventional (WURC) activity? Under ***Berkheimer*** (MPEP 2106.05(d)), an examiner asserting a limitation is WURC must support that factual conclusion with an express statement in the specification, court decision, publication, or proper Official Notice.

---

## 4. Anticipation (35 U.S.C. §102; MPEP 2131)

- A single reference must disclose **every limitation arranged as required by the claim** (MPEP 2131). Picking unrelated elements from different embodiments without a clear teaching to combine them fails §102.
- **Inherency (MPEP 2112)**: An unstated feature is inherent ONLY if it **necessarily** flows from the explicit disclosure — mere possibility or probability is insufficient. The examiner must provide a factual basis or sound technical reasoning.
- **Enablement of prior art**: The reference must enable a PHOSITA to make the claimed subject-matter (presumed for US patents, rebuttable with evidence).

---

## 5. Obviousness (35 U.S.C. §103; *Graham* & *KSR*; MPEP 2141–2145)

Evaluate every §103 rejection against the required *prima facie* case:

1. ***Graham* Factual Inquiries (MPEP 2141)**:
   - Scope and content of the prior art (is each reference **analogous art** — same field of endeavor or reasonably pertinent to the problem? MPEP 2141.01(a));
   - Differences between the prior art and the claimed invention;
   - Level of ordinary skill in the art (PHOSITA);
   - Objective evidence of non-obviousness (secondary considerations — MPEP 716).
2. ***KSR* Rationales (MPEP 2143, A–G)**: Check which rationale the examiner invoked (combining prior-art elements, simple substitution, known technique to improve similar devices, obvious to try, etc.) and whether the action supplies **"articulated reasoning with some rational underpinning"** — conclusory assertions ("it would have been obvious to combine") are legally deficient.
3. **Key Rebuttal Vectors**:
   - **Missing limitation**: The combination as proposed still omits at least one claimed limitation or relationship.
   - **No motivation / impermissible hindsight**: The examiner used the applicant's own disclosure as a roadmap (MPEP 2142).
   - **No reasonable expectation of success**: Unpredictable interaction or technical incompatibility.
   - **Teaching away / principle of operation (MPEP 2143.01)**: Modification renders the primary reference unsatisfactory for its intended purpose, changes its principle of operation, or runs counter to an explicit warning in the reference.
   - **Secondary considerations (MPEP 716; 37 CFR 1.132)**: Unexpected results (commensurate in scope with claims), commercial success with nexus, long-felt unmet need, failure of others, copying. Flag when a 1.132 declaration should be considered `[review]`.

---

## 6. Specification & Definiteness (35 U.S.C. §112 & §132)

- **§112(a) Written Description (MPEP 2163)**: Specification as filed must reasonably convey to a PHOSITA that the inventor had **possession** of the claimed subject-matter (watch broad genus claims, functional claiming, and unsupported negative limitations).
- **§112(a) Enablement (MPEP 2164)**: Specification must enable making and using the **full scope** of the claimed invention without undue experimentation (*Wands* factors; *Amgen v. Sanofi* for functional genus claims).
- **§112(b) Definiteness (MPEP 2173)**: Claims must inform a PHOSITA with reasonable certainty (at USPTO: clear boundaries under BRI). Check missing antecedent basis, conflicting dependencies, relative terms without spec standard, and §112(f) missing structure/algorithm.
- **§132 New Matter**: No amendment may introduce new matter into the disclosure.

---

## 7. Prosecution Estoppel, Reply Completeness & Duty of Candor

- **Prosecution History Estoppel (*Festo*)**: Narrowing a claim by amendment for a substantial reason related to patentability triggers a **presumption of surrender** barring the Doctrine of Equivalents for the surrendered territory. Clear and unmistakable **arguments** can also create prosecution disclaimer. Always flag narrowing amendments and characterizations inline with `[review]`.
- **Complete Reply (37 CFR 1.111(b)–(c))**: A reply must specifically point out supposed errors in the examiner's action, address **every** ground of objection and rejection, and show how any amended claims avoid the references.
- **Examiner Designation Duty (37 CFR 1.104(c)(2))**: For complex or lengthy references, the examiner must designate the pertinent parts relied upon. Missing pin-citations are a valid procedural point for the attorney.
- **Duty of Disclosure / IDS (37 CFR 1.56 & 1.97)**: References cited in foreign counterpart search reports or office actions (EPO, PCT, CN, JP, DE, KR) may be material to patentability. Cross-check counterpart citations against the US file wrapper and flag any uncited family art for an IDS `[review]`.
