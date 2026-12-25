# Ticket — Suggest passages

- **Status:** Approved by the founder on 2026-12-25. A patent attorney has not judged the suggestions yet.
- **For:** the open rows of the [basis check](0003-ticket-basis-check.md).
- **Mockup:** [0004-suggest-passages-mockup.html](0004-suggest-passages-mockup.html) (public case EP 3 606 289, real output of an AI test).

## Goal

The basis check finds the same words. Many amendments use other words, and the attorney then searches the application by hand. With one click, AI suggests up to three passages for each open row. Each has a different meaning and names its weak point. The attorney chooses one, several or none.

**AI suggests. PatBeam checks the quote. The attorney decides.** The word check does not change and still uses no AI.

## What the test showed

One run of Claude on five public cases, outside the app: 36 additions, 50 suggestions.

| Question | Result |
|---|---|
| Quotes that are in the application | 50 of 50 |
| Known places found again (hidden control rows) | 16 of 18; the other 2 are only grammar |
| Suggestions for open rows, judged by a second AI | 27 good, 2 partly useful, 0 wrong |
| Rows where a better passage was missed | 5 of 18 |

These are not the judgments of an attorney. The run was a full agent run. The app will use one plain question, so the quality must be measured again.

**Measured again on 2026-12-25** with one plain question per case (`packages/patbeam-mcp/scripts/measure-suggestions.mjs`, ChatGPT `gpt-6.2-sol`, one run, 10 to 35 seconds per case):

| | First test | Plain question |
| --- | --- | --- |
| Open rows with a suggestion | 14 of 18 | 14 of 18 |
| False quotes | 0 of 50 | 0 of 24 |
| Second AI: good / partly / wrong | 27 / 2 / 0 | 19 / 2 / 0 |
| Second AI: weak point correct | 28 of 29 | 19 of 21 |
| Second AI: rows with a better passage missed | 5 of 18 | 6 of 18 |

The 3 notes on "Same words" rows were all true. One repeats another. One names the condition "between 2 and 5 seconds" that claim 1 of EP3606289 leaves out. An attorney has not judged this run yet.

## The moves

| Move | How |
|---|---|
| Turn on AI | The first "Suggest passages" in a matter asks. It names the AI service and the text that goes there. |
| Suggest | "Suggest passages" in the "Basis" list. One question for all rows. |
| Compare | Each option shows its meaning, the quote, the place and the weak point. A click shows the passage in the application. |
| Choose | Pick one or more, then "Use as basis". Or "None of these". |
| Read a note | A "Same words" row can have an AI note, for example a condition in the same sentence that the claim leaves out. |

## Rules

1. **A quote that is not in the application never shows.** This also applies to quoted words in a weak point or a note, which can come from the claims too. The word finder of the basis check looks for each quote. The screen and the table show the text of the application, not the copy of the AI. (In the test, the finder accepted 8 of 100 false quotes: shorter phrases that are also in the text.)
2. **A suggestion is not a basis.** It has no green, yellow or red. Only a chosen passage goes in the table, as "Chosen by you".
3. **AI never changes a result.** A note on a "Same words" row stands beside the result. It quotes the condition that the claim leaves out. When the claim has these words, there is no note.
4. **Three options at most, no score.** "No passage" is a correct answer and gives its reason.
5. **The list says that AI can miss a passage.**
6. **AI is off until the person turns it on,** for this matter, on this computer and for this AI service. New claims can be secret, and so can an application before its publication. In a shared folder, the yes of one person does not count for another.
7. **Only two texts go out:** the application as filed, without claims from after the filing, and the amended claims with their added texts. No file name, no matter name, no other file.
8. **The question has no tools.** Text in a document cannot make the AI open or change something. The answer shows as plain text. An AI service that runs its own agent, such as Claude Code or Codex, has its own tools, so PatBeam refuses it before anything goes out.
9. **A suggestion belongs to one version.** After a change of the claims, a row with other words has no suggestion. After a change of the application, all suggestions go.

## Work: four pull requests

1. **Rules** — `packages/patbeam-craft/src/basis/suggest.ts`. Pure functions: make the question, read the answer, check each quote, drop what fails. A choice can hold more than one passage: an optional field `more` in the choice file. An older PatBeam then still reads the first passage.
2. **The call** — one new app method in `crates/goose`: a single question to the AI service that the person already uses, with no tools and no chat. `complete_one_shot` exists, but it turns thinking off, so the method needs its own setting. List it in `PATBEAM.md`.
3. **Measure** — a script runs the five cases through this call and writes a sheet for the attorney. **Stop here if the result is clearly worse than the test.**
4. **Screen** — the question before the first use, the button, the options, the notes and the choice of several passages, in `ui/desktop/src/workbench/basis/`. With an AI service that runs its own agent, the button shows which kind of service to connect. The answer stays in `.patbeam/basis/suggestions/` as it came, so nobody pays twice. PatBeam looks for each quote again each time it reads the answer, because the claims can change and another person can change the file.

Requests 1 to 3 do not depend on the attorney's answers. Request 4 does, so its texts and its order can change after them.

## Tests

Each test names a wrong implementation that it must reject.

1. **False quote.** An answer with one changed word gives no option. Must reject: a screen that shows the answer as it came.
2. **Text of the application.** A quote with other articles or reference signs shows as it is printed. Must reject: a copy from the AI in the table.
3. **Later claims.** EP 4 443 632: the claims from after the filing are not in the question, and a quote that is only there gives no option.
4. **No yes, no call.** Before the person says yes, nothing goes out. With another AI service, PatBeam asks again.
5. **Bad answers.** Broken JSON, an unknown row or ten options give a clear message or are cut. The word check stays on screen.
6. **Two passages.** Both are in the table, in the order of the choice. `check_basis` returns both.
7. **Old file.** A choice from before this change still works.
8. **A claim changes while the AI answers.** The answer does not go to the wrong row.

## Before the release

- No false quote on screen, in five cases and three languages.
- An attorney judges each suggestion of the five cases. Proposal: the first option is one that they would cite in at least two of three rows, and none is misleading.

## Not in this ticket

A legal verdict, other claim words, the text of the reply letter, explanations of deletions, passages from drawings, and AI that runs by itself after a save.

## Decisions of the founder, 2026-12-25

1. **"Same words" rows get AI notes in the first version.** The most useful finding of the test was there: the claim leaves out "between 2 and 5 seconds".
2. **AI is turned on for each matter,** not one time for all. The secrecy is different for each client.
3. **Requests 1 to 3 start before the attorney answers.** Request 4 waits for the answers. *Changed later on the same day:* request 4 starts without them. The two points under "Before the release" stay.
