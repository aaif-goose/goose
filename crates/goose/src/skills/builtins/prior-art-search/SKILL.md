---
name: prior-art-search
description: "Structured multi-office prior-art search across EPO OPS, USPTO ODP, and OpenAlex/arXiv non-patent literature. Use when searching novelty or inventive-step art, probing CQL/Lucene queries, building a reproducible query log, or mapping prior art against claim features."
metadata:
  last_verified: "2026-12-21"
  freshness_window: "180d"
  jurisdictions: "EPO, USPTO, DE, PCT"
---

# Prior-Art Search

Run a reproducible, multi-track prior-art search across live patent offices (EPO OPS, USPTO ODP) and non-patent literature (OpenAlex, Semantic Scholar, arXiv), separating novelty from inventive step and verifying every mapped passage against retrieved full text.

> **Reference guide:** Load `prior-art-search/references/search-syntax-and-craft.md` via `load_skill` when constructing EPO CQL or USPTO Lucene queries, checking CPC verification rules, formatting a Search Statement block, or handling missing-key/outage escalation.

## Step 1: Scope & Decompose the Subject

1. **Establish the critical date and confidentiality posture.**
   - Read local matter documents with `read_pdf` or `read_docx` (verify cited passages via `find_passage` for clickable `patbeam://open` links; inspect any prompt annotations with `read_annotation`).
   - Identify the exact critical date (earliest priority date or filing date). If searching an **unfiled** disclosure, generalize distinctive proprietary details before any public search, or confirm scope with the attorney first.
   - Check which patent-office API keys are live via `patent_office_status` (or `<patent-office-keys>` in `<turn-context>`).
2. **Decompose into discriminating technical features.**
   - For a claim: parse preamble, transition (`comprising` / `consisting of`), and numbered elements (`[1a]`, `[1b]`, ...) verbatim. Separate independent from dependent claims.
   - For an invention description: list essential technical features, optional embodiments, and one synonym row per feature (claim wording, structural equivalents, functional wording).
   - Identify the **Discriminating Term** (or discriminating feature pair) that separates this invention from its general technology field. Never treat a broad field label ("AI", "sensor") or a single CPC class as discriminating.
3. **Verify CPC/IPC classifications.**
   - Extract candidate CPC/IPC symbols (including 2000-series indexing codes) from retrieved seed documents (`get_fulltext` / `search_patents`). Never guess or invent classification codes; mark any unverified code explicitly.

*Done when:* Every essential feature has a synonym row, a discriminating term or pair, a critical date, and verified CPC/IPC candidates (if available).

## Step 2: Build, Probe, and Log Queries

Load `prior-art-search/references/search-syntax-and-craft.md` and call `get_search_syntax` if you need exact provider grammar (`epo_ops`, `uspto`, `epo_register`).

1. **Probe hit counts before reading results.**
   - **EPO OPS (`search_patents`, `provider: "epo_ops"`):** probe with `range: "1-1"`, `details: false` and read `total`.
   - **USPTO ODP (`search_patents`, `provider: "uspto"`):** remember `applicationMetaData.inventionTitle` searches titles only (no abstract/claims); probe with `limit: 1` and read `count`.
   - **Count calibration:** >1,000 hits -> add the next discriminating feature or narrow subgroup; <10 hits -> broaden (drop classification, OR synonyms, widen date window).
2. **Emit a reproducible Search Statement block** for each primary query (`Search Statement v1`, `v2`, ...) showing concepts, synonyms, CPC codes, exact syntax, hit count, and (for EPO CQL) a properly encoded Espacenet link.
3. **Handle non-hit outcomes honestly:**
   - *Missing API key:* complete all live offices and keyless NPL fully, log the unsearched office as a **Missing-Key Gap** (directing the user to PatBeam Settings -> Extensions -> PatBeam Patent Data), and never silently bypass a key-gated office with web scraping.
   - *Outage / rate limit:* retry once or note the service outage as an open gap — never report an outage as "no prior art".
   - *Clean zero:* reformulate (synonyms, drop CPC filter, sibling office) before concluding zero hits.

*Done when:* Every live office has probed, calibrated queries recorded in the query log.

## Step 3: Execute Independent Search Tracks

Run all applicable tracks bounded by the critical date (and, when relevant to novelty, run a separate check for earlier-filed / later-published applications under Art. 54(3) EPC or 35 U.S.C. §102(a)(2)):

1. **Keyword track:** EPO OPS and USPTO ODP using discriminating synonym groups.
2. **Classification-only track:** main CPC group AND 2–3 verified indexing codes + date cutoff (no keywords) to catch art using different terminology.
3. **Non-patent literature (NPL) track:** `search_npl` (OpenAlex) first, followed by `search_academic` (arXiv / Semantic Scholar) for computing, physics, and preprints. Verify exact publication dates against the critical date (year filters are coarse).
4. **Examiner baseline & citation-hop track:** if starting from a known patent/application, run `examiner_baseline` and `get_citations` (one hop backward/forward from the closest hits) to capture art examiners already relied on.

*Done when:* All live tracks have executed, pagination rules were observed (results arrive newest first — never judge a large set from page 1), and every query + hit count is logged.

## Step 4: Collapse Families & Read Full Text

1. **Deduplicate by patent family** using `get_patent_family`, not raw publication number (OPS returns one family representative, which may be a CA/WO/JP sibling of a US/EP reference).
2. **Read full text before mapping.** Retrieve `get_claims`, `get_description`, `get_fulltext`, and `get_patent_image` (for critical drawings/numerals) for every candidate you intend to cite or chart.
3. **Record read depth and kind codes strictly.** Preserve exact kind codes (`A1` vs `B1`, `A1` vs `B2`) and label each reference `full text read` vs. `abstract/biblio only`. Never map a claim limitation from an abstract alone without flagging `[review — abstract only]`.

*Done when:* Every shortlisted reference has verified dates, family grouping, kind code, and full-text verification for any mapped limitation.

## Step 5: Separate Novelty vs. Inventive Step & Deliver Output

Never collapse novelty and inventive step into a single blended claim:

- **Novelty / Anticipation (`X`):** single reference disclosing every limitation explicitly or inherently before the critical date (Art. 54(2)/(3) EPC; 35 U.S.C. §102). A genus does not anticipate a species without an explicit narrowing disclosure.
- **Inventive Step / Obviousness (`Y`):** combination of references (Art. 56 EPC Problem-Solution Approach: CPA -> distinguishing features -> technical effect -> objective technical problem -> could-would; or 35 U.S.C. §103 *Graham*/*KSR* motivation + reasonable expectation of success). Note: Art. 54(3) EPC documents are novelty-only and **never** usable for Art. 56 inventive step.
- **Background (`A`):** general technological state of the art.

### Deliverable Structure

1. **Search Scope & Gaps:** critical date, offices/NPL searched, any missing-key or outage gaps, and read coverage.
2. **Ranked Closest References Table:** Publication number (with kind code), family, publication/effective date vs. critical date, `X`/`Y`/`A` tag, `of record` vs. `NEW`, and read depth.
3. **Verified Feature Matrix:** claim/feature rows against shortlisted references with verbatim quotes, exact pin-cites (and `patbeam://open` links for local PDFs), and explicit gap cells (`Not disclosed` / `Implicit [review]`).
4. **Novelty vs. Inventive-Step Assessment:** concise separation of single-reference risks, combination rationales, and remaining distinguishing features.
5. **Reproducible Query Log:** every Search Statement and tool call with exact query string, provider, and hit count (including 0-hit queries).
6. **Optional Interactive View:** offer `create_app` (or `iterate_app`) to render an offline filterable Feature Matrix & Query Log View with clickable `patbeam://open` links.

## What This Skill Does Not Do

- Does **not** render a binding legal opinion on patentability, validity, or infringement (analytical search support for qualified patent counsel only).
- Does **not** fabricate patent numbers, CPC codes, publication dates, hit counts, or unretrieved passages.
- Does **not** silently bypass a missing-key office with web scraping or treat an API outage/key gate as "no prior art found".
- Does **not** clear a product for launch (use `fto-triage` for Freedom-to-Operate screening).
- Does **not** overwrite existing `.docx` files in the matter folder.
