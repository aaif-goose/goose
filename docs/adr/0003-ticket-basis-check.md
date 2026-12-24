# Ticket — Basis check

- **Status:** Approved by the founder on 2026-12-21, with the three recommended decisions.
- **For:** [ADR 0002](0002-patbeam-craft-workbench.md), "After the eight tickets": the verbatim basis check of Art. 123(2) EPC.
- **Mockup:** [0003-basis-check-mockup.html](0003-basis-check-mockup.html) (all data invented).
- **Date:** 2026-12-21.

## Goal

The attorney amends claims in Word. For each addition, PatBeam shows whether the application as filed has the same words, and where. One click goes to the passage. One click makes the basis table for the reply letter.

The check compares words. It never says that an amendment is allowed. That decision belongs to the attorney.

## The moves

| Move | How |
|---|---|
| Mark the application as filed | "Mark as filed" in the menu of a file. One time for each matter. |
| Check | "Basis" in the tool row of a Word file. It runs again after each save in Word. |
| Go to a passage | Click a row or a marked addition. The application opens in the other pane at the passage. |
| Choose a passage | Select text in the application, then "Use as basis". It is for additions with no exact words. |
| Make the basis table | "Make basis table" makes a new Word file in the job. |

## The results

| Result | When | Text in the UI |
|---|---|---|
| **Same words** | The application has the addition together with the words around it | "Same words" and the place |
| **Different context** | The application has the added words, but not with the words around them | "Part of the phrase found: …" and the places. If the addition itself is there only in parts: "Parts found, but not together" and the places. If only single words are there: "Words found, but not together" |
| **Not found** | The application does not have the added words | "No exact words found" |
| **Chosen by you** | The attorney chose a passage | "Chosen by you" and the place |
| **Deletion** | Text was removed | "Deleted. Check by hand." |

**Replacement.** When an addition stands directly at a deletion, one row shows both, for example "glued" with "Replaces: clamped". No deletion is left out.

**Also in the same sentence.** When a passage names a part that the claim does not name, the row lists the part, for example "Also in this sentence: fibre layer (18)". This points to a possible intermediate generalisation (Guidelines H-V, 3.2.1). It is a hint, not a result.

## Rules

1. **An addition is checked with its context.** "Circular" in "circular recess" does not get "Same words" because the application has "circular flange". The compared phrase is the addition plus the words on each side, up to the next comma, semicolon or colon, and at most four words on each side.
2. **Only exact words count.** The comparison ignores letter case, white space, line-end hyphens, ligatures, the form of quotes and dashes, reference signs, and "a", "an" and "the" (German and French: the articles). It uses no synonyms, no word stems and no AI.
3. **The source is only the file marked as filed.** Never a later version, the granted text, or the priority document. The mark keeps the SHA-256 of the file. If the file changes, the check stops and says so.
4. **Text that was not read is reported.** Pages with no text show as "3 pages have no text and were not checked". Text from OCR shows "from OCR". "Not found" on an incomplete text says "in the text that was read".
5. **One language.** If the claims and the application are in different languages, the check does not run and says why.
6. **A place is never guessed.** The place is the paragraph number or the printed page and line. If the document prints none, it is "sheet 7 of the PDF".
7. **The check changes no document.** It accepts nothing and blocks nothing. It does not change the gate for the filing pair.
8. **All tracked additions are checked,** from each author. If the file has no tracked changes, the person picks the version to compare with, as for the filing pair.

### Details fixed during the work on the rules

- **Claim language ends a phrase, as a comma does:** "wherein", "characterised in that", "according to claim 1" and the German and French forms. A description does not use these words, so without this rule almost no feature gets "Same words".
- **A short phrase goes past the comma.** With fewer than three words, the words after the comma count too. One word alone never gets "Same words".
- **A long addition is divided** at a semicolon, a colon, a full stop and at claim language. Each part gets its own row.
- **Letter case counts for units and for single letters:** "5 MPa" is not "5 mPa".
- **A value is compared as a whole.** "5 mm" is not in "1.5 mm", and "of 20" is not in "of 20 to 40".
- **"Different context" gives the longest part of the phrase that the application has,** so that the attorney sees how near it is.
- **If the addition itself is not there as a whole, the row gives its longest parts** (three words or more), then the words that are in no part. The check on real files showed that single words alone hide the original claim that is nearly the same.
- **A claim that is deleted in full keeps its own number,** with "(deleted)". The amended claims can use the same number again. If text without a number follows, the claim is not deleted in full: its rest is now in the claim before it, and the row says so.
- **A new claim number has no row** (added on 2026-12-24). A table for EP 3 723 161 had 18 rows with no basis, and 7 of them were only numbers. One line gives all new numbers: "Claims renumbered: 3 to 2, 4 to 3". A changed reference has no row only when each claim that it names is the same claim as before. "Claim 9" to "claim 4" stays a row when claim 9 is not the new claim 4, because the claim then depends on another claim. PatBeam also keeps the row of a reference when it cannot know the old numbers: one new number is already accepted, or Word makes the numbers itself.
- **The codes of the cover page, such as "(43)", are not reference signs.** Each code starts a new field, and no phrase goes from one field to the next.
- **An addition with no words** (a reference sign, a comma, "wherein") is listed as "not compared".
- **A line number** is given only when the page prints line numbers and the count between them is correct.
- **Claims from after the filing are not a basis.** An A1 can print amended claims (Rule 137(2) EPC) below the claims as filed, and a WO publication can print Article 19 claims. PatBeam leaves them out, from their heading up to the drawings, and says so. The check on five real A1 files found this fault: EP 4 443 632 gave a wrong "Same words".
- **A Word file with tracked changes** cannot be the application as filed: it has no single text.

### Details fixed during the work on the workbench

- **The mark is in `.patbeam/basis/source.json`,** not in `matter.json` as first planned. `matter.json` accepts no unknown field, so an older PatBeam could not open a matter with the mark. Each chosen passage is its own file, so two people in a shared folder do not write over each other.
- **"Mark as filed" is also in the empty "Basis" list,** for the PDF that is open beside the claims.
- **A chosen passage belongs to one version of the application.** After the marked file changes, the check stops. After a new mark, the old choices do not show.
- **While "Basis" is open, "Accept" and "Reject" are hidden,** so that a click on an addition goes only to its passage.
- **Added text that no row compares** has a neutral grey background, never a result colour.
- **In a Word application, "Use as basis" is in the list,** because the menu on a selection exists only for PDF files.
- **OCR starts only with "Read with OCR",** for the pages that have no text.
- **A Word file with no tracked changes** (rule 8, added on 2026-12-24): "Basis" asks for a version from the history and then shows the changes since that version. PatBeam never picks the version, because a wrong one hides amendments. The choice is not kept when the document closes.
- **Open tracked changes in the chosen version count as amendments.** The typical case: the attorney opened the claims with tracked changes and then accepted them all in Word. In a version of a filing pair they count as accepted, because that text was filed.
- **The comparison matches paragraphs as the marked-up copy of the filing pair does.** For files with no paragraph IDs of Word, both now use the pairs with the highest total word overlap. Before, one deleted claim moved each comparison after it to the wrong claim.
- **The notes of the basis table name the version.** `check_basis` of the agent still needs tracked changes: it cannot read the history.

## Basis table

A new `.docx` with three columns: claim, amendment, basis in the application as filed. It names the source file. A row with no passage stays visible with "Basis to be added". Deletions are listed. It never overwrites a file.

### Details fixed during the work on the table and the agent

- **The table shows first in a window.** "Make Word file" then writes `<claims> - Basis table.docx` beside the claims, adds it to the job and opens it.
- **Only "Same words" and "Chosen by you" give a basis.** A part of a phrase is not a basis, so its row says "Basis to be added".
- **A claim that is deleted in full needs no basis.** Its row says "Claim deleted" and does not count as open. Decision of the founder, 2026-12-24.
- **A word that the PDF divides at a line end is one word in the table.** The claim shows the spelling: "faisceau", but "semi-conducteur". In a chosen passage, another place in the application must show it, or the word stays as printed. Line numbers of the margin are left out.
- **The table is in the language of the application** (English, German or French): title, headings, places and quotation marks. The notes below it are for the attorney and stay in English.
- **The hint "Also in this sentence" is not in the table.** It is for the attorney, not for the examiner.
- **What is open is below the table:** rows with no basis, pages with no text, quotes from OCR, additions with no words (each text one time), and new claim numbers. The attorney deletes these lines before the filing.
- **A chosen passage is extended to full words.** A selection can start inside a word.
- **`check_basis` uses only the file that the attorney marked,** and the passages that the attorney chose. It never picks a file. It has no OCR, so it reports pages with no text.
- **"Ask the agent"** puts the row and its result in the message. The attorney reads it and sends it.

## Scope

Three pull requests:

1. **Rules** — `packages/patbeam-craft/src/basis/`: additions from the redline model, normalisation, comparison, places, parts in the same sentence. Pure functions, no UI.
2. **Workbench** — "Mark as filed", the "Basis" button and list in the review pane, the jump, and "Use as basis". The data is in `.patbeam/basis/`.
3. **Table and agent** — "Make basis table", and a read-only tool `check_basis` in `patbeam-mcp`. The skill `amendment-basis-audit` uses the tool and then does the legal part.

**Reused:** `buildRedlineModel`, `extractReferenceNumerals`, `parseClaims`, the text rules of `quoteAnchor.ts`, the OCR cache, and the open-beside route of `patbeam://open`.

**Not in this ticket:** a legal verdict, suggested wording, Art. 76(1) with a parent application, Art. 123(3), drawings as basis, translations, and a check while the person types in Word.

## Tests

Each test names a wrong implementation that it must reject.

1. **Context.** "Circular recess" against a text with "circular flange" and "recess" gives "Different context". Must reject: a search for the added words only.
2. **No false "Same words".** Over many generated texts, each "Same words" result has the full phrase in the source after the rules above. Must reject: a fuzzy comparison.
3. **Exact place.** Each place, opened again, shows the quoted words on that page. Must reject: the PDF page number used as the printed page.
4. **Incomplete text.** A fixture with one scanned page never gives a plain "Not found". Must reject: a check that ignores empty pages.
5. **Changed source.** One changed byte in the marked file stops the check.
6. **No change to files.** The bytes of the claims and of the application are the same after the check.
7. **Three languages.** Hand-checked EN, DE and FR examples.
8. **Real use.** On five public EP files, two people check each result by hand. A single wrong "Same words" blocks the release of the feature.

## Decisions of the founder

1. **Which file can be marked as filed?** Decision: the filed PDF or Word file, and also the published A1. The table then names the source, because a paragraph number of the A1 is not a place in the filed pages.
2. **Does the check block the filing pair?** Decision: no. A block would be a fixed step, and a missing exact match can be correct.
3. **Do we use green, amber and red?** Decision: yes, always with a text and a different line style. Green says "Same words", never "Supported".
