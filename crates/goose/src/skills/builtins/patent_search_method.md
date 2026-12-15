---
name: patent-search-method
description: "Core method for patent prior-art, novelty, invalidity, and claim-mapping searches across EPO, USPTO, and non-patent literature. Use when structuring a multi-track patent search or mapping references element-by-element against claims."
---

# Patent Search & Claim Mapping Method

An optional, user-overridable method compiled into FlowLeap Patent Agent. Place your own copy in `~/.agents/skills/patent-search-method/SKILL.md` to customize it (your copy always overrides this built-in skill).

## Steps

1. **Decompose the subject**
   - For a claim: split into preamble, transition (`comprising` / `consisting of`), and numbered elements at semicolons and `wherein` / `configured to` clauses. Preserve verbatim text.
   - For an invention description: extract essential features, optional embodiments, and a synonym row per feature.
   - Verify candidate CPC/IPC codes against the classification scheme or a known seed patent's full classification list; never guess codes.
   - *Done when*: each essential feature has a synonym row and verified CPC/IPC candidates.

2. **Build, probe, and refine queries**
   - Anchor each query on the most discriminating technical feature combination and carry every user constraint (dates, assignees including subsidiaries, classifications).
   - Probe hit counts with a small range before reading results: >1,000 hits → add a discriminating feature; <10 hits → broaden synonyms or drop one constraint.
   - *Done when*: each active patent office has a probed, scoped query.

3. **Run independent search tracks**
   - **Keyword track**: across all in-scope patent offices (e.g., EPO OPS and USPTO ODP).
   - **Classification-only track**: main group + 2–3 indexing codes with date cutoff and no keywords to catch alternative terminology.
   - **Non-patent literature (NPL)**: OpenAlex / academic search bounded by the critical date, unless excluded.
   - **Citation hop**: backward and forward citations one hop from the closest hits.
   - *Done when*: all in-scope live sources have been searched and any missing-key or outage gap is logged explicitly.

4. **Read full text & collapse families**
   - Collapse duplicate hits by patent family rather than raw publication number.
   - Read full claims/description (not abstracts alone) before mapping any element to a reference. Record read depth (`abstract/biblio only` vs. `full text read`).
   - Preserve exact kind codes (`A1`/`A2` vs `B1`/`B2`).
   - *Done when*: every candidate cited in the chart has been verified against retrieved full text.

5. **Tag & map element-by-element**
   - Tag retained references relative to the critical date: **X** (alone anticipates / renders obvious), **Y** (obviousness in combination), **A** (background).
   - Map X/Y references in an element-by-element table quoting exact disclosing passages with document number + claim/paragraph anchors. Mark uncovered elements as gaps or potential points of novelty.
   - *Done when*: every element row has a verbatim sourced anchor or an explicit gap note.
