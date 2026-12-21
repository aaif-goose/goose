# Added-Matter & Written-Description Checklist

> Reference for `amendment-basis-audit`. Last verified: `2026-12-21` (`freshness_window: 180d`). Verify Enlarged Board / Federal Circuit developments on items marked `[review]`.

## 1. EPO Gold Standard (Art. 123(2) & Art. 76(1) EPC; G 2/10)

An amendment is allowable **only** within the limits of what a skilled person would derive **directly and unambiguously**, using common general knowledge, and seen objectively and relative to the date of filing, from the **whole** of the documents as filed (claims, description, and drawings — **not** the abstract or priority document unless incorporated under strict R. 56/56a conditions).

- **Divisionals (Art. 76(1) EPC)**: The exact same gold standard applies. For multi-generation divisionals (grandchild/great-grandchild), the claimed subject-matter must be directly and unambiguously derivable from **every single ancestor application as filed** all the way back to the root filing (G 1/05, G 1/06).
- **Rule 137(4) EPC**: Every submission amending claims must identify all amendments and indicate their exact basis in the application as filed.

---

## 2. The 7 Added-Matter Traps (EPO Primary Audit)

### Trap 1 — Terminology & Qualifier Shifts
- Substituting a broader term (`bolt` → `fastener`, `copper` → `metal`, `bonded` → `coupled`) without explicit generic disclosure in the spec is added matter.
- Dropping a qualifier (`substantially planar` → `planar`, `rigid housing` → `housing`) or tightening a transition (`comprising` → `consisting of`) shifts scope — always flag `[review]`.

### Trap 2 — Intermediate Generalization (Guidelines H-V, 3.2.1)
Extracting an isolated feature from a specific embodiment, worked example, or figure and inserting it into a broader claim is allowable **only** if **both** conditions hold:
1. The feature is **not inextricably linked** (structurally or functionally) to other omitted features of that embodiment; and
2. The **overall disclosure** justifies generalizing the isolated feature.
- **Audit action**: Never rely on a single sentence. Read the entire embodiment section and inspect the corresponding figure. List every co-disclosed neighbor feature that was omitted and explain why it is (or is not) functionally/structurally coupled. If in doubt, flag `BORDERLINE [review]` or `HIGH RISK`.

### Trap 3 — Combining Separate Embodiments & Multi-List Selections (Guidelines H-V, 3.2 & 3.3)
- **Separate embodiments**: Features described in distinct embodiments (`Fig. 2` vs. `Fig. 5`) cannot be combined unless the application as filed provides an explicit pointer or general teaching that those features may be combined (mere boilerplate "features of different embodiments may be combined" is often scrutinized strictly by EPO examiners — flag `[review]`).
- **Selections from lists**:
  - Choosing **one** item from a single disclosed list is normally allowable.
  - Combining selections from **two or more independent lists** of some length singles out a new, undisclosed combination — **HIGH RISK** unless there is a concrete pointer (e.g., a worked example, dependent claim chain, or explicit "preferably X with Y" statement).

### Trap 4 — Feature Deletion or Replacement (Guidelines H-V, 3.1)
- Removing a feature from an independent claim is judged strictly under the **gold standard** (the historical three-point "essentiality test" of T 331/87 is at most a helpful aid, never a replacement for G 2/10).
- Check whether the deleted feature was presented as mandatory or closely tied to the disclosed technical effect.

### Trap 5 — Numerical Ranges & Endpoints (Guidelines H-V, 3.3)
- **Generally allowable**: Combining the upper/lower endpoint of a general range (`10–100 °C`) with an endpoint of a disclosed preferred sub-range (`20–80 °C`) to form `10–20 °C` or `80–100 °C` (check that the excluded middle does not hide an undisclosed preference).
- **High risk**: Taking a discrete value from a specific **worked example** (e.g., `Example 3: 47.5 °C` measured alongside specific catalyst/pressure) as a new range endpoint — frequently rejected as an unallowable intermediate generalization unless the value is expressly presented as independently variable.

### Trap 6 — Disclaimers (G 1/03, G 2/10, G 1/16)
- **Undisclosed disclaimer** (excluding subject-matter *not* disclosed in the application as filed — **G 1/03 & G 1/16**): Allowable **only** to:
  1. Restore novelty over **Art. 54(3)** prior art;
  2. Restore novelty over an **accidental anticipation** under Art. 54(2) (unrelated remote field — extremely rare); or
  3. Disclaim subject-matter excluded from patentability under **Art. 52–53** for non-technical reasons (e.g., surgical methods).
  *Additional G 1/16 constraint*: Must not remove more than necessary, must remain clear (Art. 84), and **cannot make a technical contribution** (cannot help establish Art. 56 inventive step or Art. 83 sufficiency).
- **Disclosed disclaimer** (excluding an embodiment disclosed in the application as filed — **G 2/10**): Tested directly under the gold standard — does the **remaining** subject-matter in the claim stay directly and unambiguously disclosed?

### Trap 7 — Features Derived Solely from Drawings (Guidelines H-V, 6)
- Features shown only in drawings can support an amendment **only** if their structure and function are clearly, unmistakably, and fully derivable from the drawings by the skilled person and are consistent with the description.
- Never extract unstated relative dimensions, angles, or proportions from schematic drawings.

---

## 3. Post-Grant Broadening & The Inescapable Trap (Art. 123(3) EPC; G 1/93)

When auditing amendments to a **granted** European patent (opposition, appeal, or limitation):
- **Art. 123(3) EPC**: Claims may never be amended in such a way as to extend the protection conferred.
- **Inescapable Art. 123(2)/123(3) trap (G 1/93)**: If a granted claim already contains an undisclosed limiting feature added during prosecution, deleting it violates Art. 123(3) while keeping it violates Art. 123(2) — flag immediately as `CRITICAL [review]` and check whether the undisclosed feature provides a technical contribution or can be replaced by a narrower, originally disclosed feature.

---

## 4. USPTO & DE (DPMA) Jurisdiction Deltas

### USPTO (35 U.S.C. §112(a) & §132; MPEP 2163)
- **Written Description ("Possession" Standard — *Ariad*)**: Asks whether the disclosure as filed reasonably conveys to a PHOSITA that the inventor had **possession** of the claimed subject-matter. Unlike the EPO, verbatim *ipsissimis verbis* wording is not required, and combining disclosed options is generally less rigid.
- **Still High-Risk in the US**:
  - Introducing **new matter** (§132) or claiming a genus supported only by a single unrepresentative species (MPEP 2163.05);
  - **Negative limitations** lacking express exclusion language or a clear disclosed reason/disadvantage to exclude the element (*Santarus*, *Novartis* `[review]`);
  - Functional / **§112(f)** limitations lacking corresponding structure or software algorithm in the specification;
  - Claiming priority under **§119 / §120** where the parent/provisional lacks full §112(a) support (silently forfeits the earlier effective filing date!).
- **Strict boundary**: Never cite US §112(a) flexibility to pass an EPO Art. 123(2) check.

### DE (DPMA / BGH — §38 & §21(1) Nr. 4 PatG)
- Same core "unmittelbar und eindeutig" (direct and unambiguous) test as EPO, though certain BGH decisions permit slightly broader functional abstraction where the skilled person immediately recognizes the generalized principle. For any dual EP/DE family, audit to the stricter EPO gold standard and note the BGH nuance inline with `[review]`.
