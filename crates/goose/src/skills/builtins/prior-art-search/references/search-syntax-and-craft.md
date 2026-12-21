# Prior-Art Search Syntax, Calibration & Escalation Craft

Reference guide for `prior-art-search`. Call `get_search_syntax` (`provider: "epo_ops"`, `"uspto"`, or `"epo_register"`) whenever you need live provider schema details.

## 1. Extracting Terms & Discriminating Concepts

1. **Keep every core noun phrase:** list every concrete material, structure, mechanism, and technical effect. OR morphological variants (`"glass ceramic" OR "glass-ceramic"`). Never drop the phrase that defines the invention without stating why.
2. **One synonym row per claim element** (not one bag for the whole invention): include the claim's exact term, structural equivalents used by other drafters, and functional phrasing.
   - Example (hydraulic actuator): `pump` -> `bidirectional, reversible, tiltable, over-centre, four-quadrant`; `chamber` -> `cap side, rod side, piston side, annulus`; `reservoir` -> `accumulator, tank, pressure compensator`.
3. **Pick the Discriminating Term (or Pair):** the specific feature or combination separating the invention from its broad field.
   - Broad field labels (`"artificial intelligence"`, `"sensor"`) and single CPC/IPC classes are **never** discriminating.
   - For a combination invention ("drone that inspects turbine blades"), the discriminating anchor is the pair: `ta=drone AND ta="turbine blade"`.
4. **Extract full CPC/IPC from seed documents:** when starting from a published patent or first-pass hit, inspect its full classification list via `get_fulltext` or `search_patents` — including 2000-series CPC indexing codes (e.g., `F15B2211/7053`), which capture technical features independent of keyword wording.

## 2. EPO OPS CQL (`search_patents`, `provider: "epo_ops"`)

| Field | Meaning | Wildcards |
| :--- | :--- | :---: |
| `ta` | Title and abstract together (preferred default) | Yes |
| `ti` / `ab` | Title only / abstract only | Yes |
| `txt` | Title, abstract, applicant, and inventor | Yes |
| `pa` | Applicant (`pa=GOOGLE*`, `pa="SIEMENS AG"`) | Yes |
| `in` | Inventor (`in="SMITH JOHN"`) | Yes |
| `ic` / `cpc` / `cl` | IPC / CPC / all classifications | No |
| `pn` / `ap` / `pr` | Publication / application / priority number | No |
| `ct` | Documents citing this publication (`ct=EP1234567`) | No |
| `pd` | Publication date (`pd<20230810`, `pd>=2020`, `pd within "2020 2023"`) | No |

**Hard EPO CQL rules (violations return an API error):**
- Keep queries to roughly **10 terms or fewer**.
- **No wildcards** on `ic`, `cpc`, `cl`, or `pn`.
- Every search term must be **>= 3 characters** (use `ti=ultraviolet`, not `ti=uv`).
- Boolean operators `AND`, `OR`, `NOT` MUST be **UPPERCASE**; multi-word phrases in `"double quotes"`.
- Parentheses must group complete `field=value` clauses — repeat the field: `(ta="glass ceramic" OR ta="glass-ceramic")` is valid; `ta=(turbine OR blade)` is rejected.
- `ta=` matches English title/abstract first; add German/French synonyms when searching DE/FR art that may carry only original-language abstracts.

**CPC Verification Rule:** Never invent or guess CPC codes — CPC reclassifies frequently (e.g., photovoltaics migrated from `H01L31` to `H10F` in 2023). Verify every code against a retrieved patent's classification list; mark any unverified code explicitly.

**Classification-Only Track:** Pair 1 main group AND 2–3 verified indexing codes with a date cutoff and **zero keywords** to catch art using unconventional terminology, e.g.:
`cpc=F15B7/006 AND cpc=F15B2211/7053 AND cpc=F15B2211/785 AND pd<20230810`

## 3. Hit-Count Probing, Pagination & Family Deduplication

1. **Always probe first:** call `search_patents` (`provider: "epo_ops"`, `range: "1-1"`, `details: false`) and read `total` (and `effectiveQuery`).
   - **> 1,000 hits:** add the next discriminating feature, tighten subgroup, or segment by date window.
   - **< 10 hits:** broaden — drop classification constraint, OR additional synonyms, step up to parent class, or widen dates.
   - **Recall vs. precision:** for novelty, invalidity, and FTO, start broad and narrow from the observed count.
2. **Pagination & ordering:** OPS returns hits **newest first**, NOT by relevance — older anticipatory art sits at the end. Maximum 100 results per page (`"1-100"`, `"101-200"`, `"201-300"`). If a set exceeds ~300 hits, narrow before scanning; **never** judge a large set or conclude "nothing found" from page 1 alone.
3. **Family deduplication:** OPS returns one representative per patent family (a known US patent may surface as its CA, WO, or JP sibling). Always collapse duplicates via `get_patent_family`, not raw publication numbers.

## 4. USPTO ODP Lucene (`search_patents`, `provider: "uspto"`)

USPTO ODP is a distinct corpus from EPO OPS (`countries: ["US"]` on `epo_ops` searches EPO's copy of US records, not USPTO ODP).

- **Title-only free text:** `applicationMetaData.inventionTitle` is the only free-text field (no abstract or claim text). Choose discriminating terms likely to appear in a patent title; never AND a narrow abstract-only detail onto a generic title.
- **Probe & paginate:** probe with `limit: 1` and read `count`; paginate with `limit` (max 100) and `offset`.
- **Date bounds:** use `range_filters`, e.g., `"applicationMetaData.filingDate 1900-01-01 2008-04-16"` for filings before a 2008-04-17 priority date.
- **Zero-hit recovery:** if a query with `cpcClassificationBag` returns 0, re-run once without the CPC filter. If still 0, run a title recall pass on the core device noun (singular + plural) and triage via full text/abstracts.
- **0 hits != missing key:** only an explicit missing-key or auth error is a key gate.

## 5. Non-Patent Literature (NPL) & Citations

1. **`search_npl` (OpenAlex) first:** use academic/paper phrasing (not patentese); set `limit` (<= 50), `page`, and `filter` (`from_year`, `to_year`, `open_access`, `type`).
2. **`search_academic` (arXiv / Semantic Scholar) second:** critical for ML/software, cryptography, physics, and preprints. Deduplicate against OpenAlex by DOI/title. If a source reports `rate_limited` or `error`, log it as a gap rather than "no literature".
3. **Verify exact publication dates:** year filters are coarse — verify month/day against the critical date before tagging any paper as prior art. Cite authors, title, venue, exact date, and DOI/arXiv ID.
4. **Citations & baseline:** use `examiner_baseline` to retrieve references examiners cited across the patent family, and `get_citations` (`type`: `all`, `examination`, `opposition`, `applicant`) for one-hop backward/forward citation expansion.

## 6. Escalation Ladder & Missing-Key Discipline

Distinguish all three non-hit outcomes cleanly:

| Outcome | Required Action |
| :--- | :--- |
| **Missing / rejected office key** | Inspect `patent_office_status` / `<patent-office-keys>`. Complete all live offices and keyless NPL fully. Log the gated office as an explicit **Missing-Key Gap** and direct the user to **PatBeam Settings -> Extensions -> PatBeam Patent Data** (never ask for API keys in chat; never silently web-scrape around a missing key). |
| **Office outage / HTTP 429 / 5xx** | Retry once cleanly; if still failing, switch to live sibling tracks and record the outage as an explicit open gap — never report an outage as "not found". |
| **Clean zero hits** | Reformulate (broader synonyms, drop CPC, sibling office, classification-only track) and log every 0-hit query before concluding no hits in that track. |

## 7. Reproducible Search Statement Block

Emit this block for each probed primary query (`v1`, `v2`, ...; never silently overwrite an earlier version):

````markdown
**Search Statement v1**: <what it targets> — <total> hits (or `not run: <reason>`)

| Concept | Synonyms | Verified CPC/IPC |
| :--- | :--- | :--- |
| <concept> | <term 1>, <term 2> | <code or none> |

```cql
<exact query string as executed>
```

[Open in Espacenet](https://worldwide.espacenet.com/patent/search?q=<URL-encoded CQL with ( as %28 and ) as %29>)

Discriminating Term: <term or pair>
````

- Use `lucene` fence (and omit the Espacenet link) for USPTO ODP statements.
- If no discriminating term is present, warn: `No Discriminating Term — this query returns the broad field rather than the specific invention.`
