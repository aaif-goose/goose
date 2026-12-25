---
name: opposition-defence
description: "Defend a granted patent for its owner in an EPO or DPMA opposition: check every attack against the cited documents, find fallback claims with basis, then offer complete defence packages to choose from: as granted, with auxiliary requests, limited now, or given up. For an attack on a patent, use invalidity-analysis."
metadata:
  last_verified: "2026-12-25"
  freshness_window: "180d"
  jurisdictions: "EPO, DE"
---

# Opposition Defence

Work for the **owner** of the patent. The first reply matters most: a fallback that comes later may not be admitted, in opposition or in an appeal. Put the attacks and the possible defences in front of the attorney, and draft only what they choose.

## Reference Module (Load Before You Offer the Packages)

- `load_skill(name: "opposition-defence/references/defence-packages.md")` — periods, limits on amendments, late requests, which packages fit, order of requests, strength, extras.

---

## Pass 1 — Lock the Case

1. **Read annotations first**: if the prompt references `[annotation <id> in <doc>, p. <page>]`, call `read_annotation`.
2. **Confirm the side and the forum**: the client owns the patent, and the case is an opposition at the EPO or the DPMA. For the opponent's side use `invalidity-analysis`. For a US review, a nullity action or a court case, say that this method does not cover its rules, and stop.
3. **Collect the texts**: the patent as granted (B publication), the application **as filed**, every notice of opposition, and each cited document. Ask for what is missing, and go on with the rest.
4. **Load the reference** and state the period with this caveat: *"Computed by the agent; attorney must confirm against the official communication and firm docketing system."*
5. **Look for parallel court cases** in the file and, where the office key is set, with `get_register_events`. They can shorten the periods, and what the owner says here can be used there. Name where you looked. Never say that there are none.

## Pass 2 — Check Every Attack

1. **List every attack of every opponent**: ground, claims, documents, and the combination. Do not merge attacks that need different answers.
2. **Check formal points**: was the opposition filed in time, are the grounds substantiated, is each document prior art for the claim in question? If a priority is attacked, check it claim by claim.
3. **Read the cited passage in the document itself**, with `read_pdf` or `get_description`. Say where the opponent's reading goes further than the text. Verify quotes with `find_passage` and attach `patbeam://open` links. Use `claim-chart` for novelty and inventive step.
4. **For inventive step**, build the problem-solution approach yourself, and compare it with the one of the opponent: closest document, difference, effect, problem, and whether the skilled person would have done it.
5. **Say honestly which attacks are strong.** The attorney needs that more than a list of arguments.
6. **Look for weak points that no opponent raised**, above all added matter in the granted claims. Report them to the attorney only. Never put them into a draft without their word.

## Pass 3 — Find the Fallbacks

1. **Go through the dependent claims as granted**, then the description. Look for features that no cited document shows.
2. **Check each fallback** against the three limits in the reference: basis in the application as filed, not broader than the granted claims, and an answer to an attack. Use `amendment-basis-audit`.
3. **Watch for the trap**: a feature that was added before the grant without basis cannot simply be deleted if that makes the claim broader. Tell the attorney at once when you find it.
4. **Compare each fallback with the products** of the client or a competitor only when the file or the attorney names them.

---

## Offer Packages (STOP BEFORE DRAFTING)

The attorney decides how much to defend. Draft nothing and change no document before they choose.

1. **Name every attack** as a point, and add the weak points that you found yourself. Mark those as *not raised by an opponent*.
2. **Build 2–4 packages** that lead to different results. Each package answers **every** attack, lists its requests in order, and says which protection remains.
3. **Give a package with fallbacks a choice of the feature**, with the exact claim wording and the basis in the application **as filed**. If there is no basis, leave it empty.
4. **Show them** with `offer_defence_packages`. PatBeam displays a chooser. If the tool refuses the offer, correct what it names and call it again. If the tool is not available, write the same content in your reply: a table (attacks × packages), the requests in order, the choices, then the recommendation.
5. **Stop.** Say in two or three sentences which package you recommend and why, and wait.

> **Confirmation Gate**: Continue only after the attorney chooses. Their message names the package, the option for each choice, the exact claim wording, the extras, and their own instructions. Their instructions win over the package.

## After the Choice

Prepare exactly the package that the attorney chose:

- **Reply**: requests first, then the answer to each attack in the order of the opposition, with the cited passages. Include a request for oral proceedings unless the attorney says otherwise.
- **Auxiliary requests**: a complete claim set for each one, with the changes marked against the granted claims, and for each one its basis, the attack it answers, and why it overcomes that attack. A request without reasons may not be admitted.
- **Description**: adapt it only where the reference says so.
- **Evidence**: list the tests or declarations that would help. Never invent data.
- **Giving the patent up**: explain the ways in the reference and what each one means. Draft the statement only on the clear word of the attorney.

Stage changes in an existing Word file with `propose_docx_changes`. Create a new `.docx` with `write_docx`. **Never** overwrite an existing `.docx`.

## Self-Validation Checklist

- [ ] Every attack of every opponent is listed, and every package answers it.
- [ ] Every cited passage was read in the document itself, or is named as not read.
- [ ] Every amended request has a basis as filed, is not broader than granted, and answers an attack.
- [ ] The period and the state of parallel court cases are given, with the source.
- [ ] Weak points that no opponent raised are in the message to the attorney and not in a draft.
- [ ] EPO and DPMA rules are not mixed.
- [ ] Nothing was drafted before the attorney chose.

## What This Skill Does Not Do

- **Does not file anything** at an office, and does not speak to the opponent.
- **Does not compute binding deadlines** or replace the docketing system.
- **Does not predict** the outcome with a percentage.
- **Does not cover** US reviews, nullity actions or cases at the Unified Patent Court.
