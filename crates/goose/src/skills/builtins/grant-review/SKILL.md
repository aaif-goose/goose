---
name: grant-review
description: "Check a case that the office wants to grant (EPO Rule 71(3), USPTO Notice of Allowance, DPMA grant): compare the office text with the last filed text, find errors and scope that was given up, then offer complete packages to choose from: approve, correct, or also file a divisional or continuation."
metadata:
  last_verified: "2026-12-25"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE"
---

# Grant Review

The last check before a patent is granted. After it, errors are hard to correct, and a divisional or continuation is soon no longer possible. Put the open points in front of the attorney with complete packages, and prepare only what they choose.

## Reference Module (Load Before You Offer the Packages)

- `load_skill(name: "grant-review/references/grant-packages.md")` — periods and effects at the EPO, USPTO and DPMA, which packages fit, choices inside a package, strength, extras.

---

## Pass 1 — Lock the Case and the Periods

1. **Read annotations first**: if the prompt references `[annotation <id> in <doc>, p. <page>]`, call `read_annotation`.
2. **Identify the document**: EPO communication under Rule 71(3), USPTO Notice of Allowance (with the Notice of Allowability and any examiner's amendment), or DPMA decision to grant. If it is an objection and not an intention to grant, use `office-action-response`.
3. **Load the reference** and state the period with this caveat: *"Computed by the agent; attorney must confirm against the official communication and firm docketing system."*
4. **State until when a further application can be filed**, and what the documents show about the parent: pending, fee already paid, or not known. Check `get_legal_status` or `get_register_events` where the office key is set. Never say that the parent is pending without a source.

## Pass 2 — Compare the Office Text With the Last Filed Text

1. **Find both texts**: the text that the office wants to grant, and the last claims, description and drawings that the applicant filed. If one of them is not in the matter folder, ask for it and go on with the rest.
2. **Compare claim by claim and paragraph by paragraph** with `read_pdf` and `read_docx`. List every change of the office: place, old words, new words, and the effect on the scope. Verify quotes with `find_passage` and attach `patbeam://open` links.
3. **Know the limit**: the text of a PDF does not show handwriting, crossed-out words or changes in drawings reliably. Say which pages the attorney has to look at. Report `same` or `changed` only when you compared all parts. Otherwise report `partly_compared` or `not_compared`.
4. **Look for errors**: wrong claim references, missing antecedents, reference numerals, claims that depend on a deleted claim, names and dates of the applicant, inventors and priority. For a full formal check use `spec-quality-check`.
5. **Check the description against the granted claims**: a passage that contradicts a claim can narrow or blur it.

## Pass 3 — Find What the Grant Leaves Open

1. **Scope that was given up**: each limitation that was added to get the grant, each cancelled claim, and each group that was not elected.
2. **Embodiments that no claim covers**: read the application as filed. Load `continuation-divisional` for the search in detail.
3. **Products**: compare the claims with the products of the client or a competitor only when the file or the attorney names them.
4. **Prior art**: say which cited document stands against a broader claim.
5. **Dates that follow the grant**: list them from the reference. Do not decide them.

---

## Offer Packages (STOP BEFORE DRAFTING)

The attorney decides whether to approve. Draft nothing and change no document before they choose.

1. **Name the points** that decide between the packages: each change of the office that matters, each error, and each piece of scope that stays open. Put trivial changes of the same kind into one point.
2. **Build 2–4 packages** that lead to different results. Each package deals with **every** point, and says which protection the client gets and what stays unprotected.
3. **Give a package with a further application a choice of its subject**, with the wording of claim 1. Quote the basis in the application **as filed** for each one. For a chain of divisionals, every earlier application must carry it. If there is no basis, leave it empty.
4. **Show them** with `offer_grant_packages`. PatBeam displays a chooser. If the tool refuses the offer, correct what it names and call it again. If the tool is not available, write the same content in your reply: the result of the comparison, a table (points × packages), the choices, then the recommendation.
5. **Stop.** Say in two or three sentences which package you recommend and why, and wait.

> **Confirmation Gate**: Continue only after the attorney chooses. Their message names the package, the option for each choice, the exact claim wording, the extras, and their own instructions. Their instructions win over the package.

## After the Choice

Prepare exactly the package that the attorney chose:

- **Approve**: a checklist of what has to be paid and filed, with the period. For the EPO, a draft translation of the claims into the other two official languages, marked for review by a translator `[review]`.
- **Correct**: the request with each correction, its reason and its basis, and the changes in the Word file with `propose_docx_changes`. For new claim wording, run `amendment-basis-audit` first.
- **Further application**: load `continuation-divisional` and `claim-drafting`, and draft the claim set with a basis table. The choice answers their confirmation gates, so ask only what still blocks the draft.

Create a new `.docx` with `write_docx`. **Never** overwrite an existing `.docx`.

## Self-Validation Checklist

- [ ] Every change of the office is listed with its place, or the comparison is reported as partial.
- [ ] The period and the end of the option for a further application are stated, with the caveat.
- [ ] Every package deals with every point.
- [ ] Every claim for a further application has a basis in the application as filed, or is shown without one.
- [ ] EP, US and DE rules are not mixed.
- [ ] Nothing was drafted before the attorney chose.

## What This Skill Does Not Do

- **Does not approve a text, pay a fee or file anything** at an office.
- **Does not compute binding deadlines** or replace the docketing system.
- **Does not certify a translation** or that two texts are identical.
- **Does not decide** on unitary effect, countries or an opt-out. It lists these decisions for the attorney.
