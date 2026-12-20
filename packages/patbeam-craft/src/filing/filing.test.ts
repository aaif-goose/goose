import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { unzipSync } from 'fflate';
import { describe, expect, it } from 'vitest';

import { encodeXmlPart, openDocx } from '../ooxml/package.js';
import { readDocxParagraphs } from '../ooxml/paragraphs.js';
import { proposeDocxChanges, type ProposedParagraphChange } from '../ooxml/propose.js';
import { acceptDocxChanges, rejectDocxChanges } from '../ooxml/review.js';
import { readZip, writeZip } from '../ooxml/zip.js';
import {
  buildFilingPair,
  checkStagedChangeGate,
  extractAcceptedTextFromMarkedUp,
  extractRejectedTextFromMarkedUp,
  selfCheckMarkedUpPair,
  verifyPdfAgainstDocx,
  verifyPdfText,
} from './index.js';

const AGENT_CLAUDE = 'Claude';
const ATTORNEY = 'Mara Keller';
const NOW = '2026-12-20T10:00:00.000Z';
const DOCUMENT = 'word/document.xml';

const CLAIM_1 = '0A000002';
const CLAIM_2 = '0A000003';
const CLAIM_3_DE = '0A000004';
const CLAIM_4 = '0A000005';
const CLAIM_4A = '0A000006';
const CLAIM_WITH_HYPERLINK = '0A000008';
const TABLE_CELL_DESC = '0A00000E';

function loadFixture(name: string): Uint8Array {
  return new Uint8Array(readFileSync(new URL(`../../fixtures/${name}`, import.meta.url)));
}

const CLAIMS_DOCX = loadFixture('claims.docx');
const CLAIMS_WITH_COMMENTS_DOCX = loadFixture('claims-with-comments.docx');

// ---------------------------------------------------------------------------------------------
// Independent verification helpers (share ZERO code with filing/pair.ts).
// Uses `fflate` + raw XML regexes + real system `unzip -t` and `xmllint --noout`.
// ---------------------------------------------------------------------------------------------

function decodeXmlEntities(text: string): string {
  return text
    .replace(/&quot;/g, '"')
    .replace(/&apos;/g, "'")
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');
}

function readDocumentXmlIndependent(docxBytes: Uint8Array): string {
  const entry = unzipSync(docxBytes)[DOCUMENT];
  if (!entry) throw new Error('Missing word/document.xml');
  return Buffer.from(entry).toString('utf8');
}

function extractParagraphXmlsIndependent(docXml: string): string[] {
  const matches = docXml.match(/<w:p(?=[ >/])[^>]*?(?:\/>|>.*?<\/w:p>)/gs) ?? [];
  return matches;
}

function extractRunTextRaw(runXml: string): string {
  let out = '';
  for (const m of runXml.matchAll(/<w:t(?:\s[^>]*)?>([^<]*)<\/w:t>|<w:tab\/>|<w:br\/>|<w:cr\/>|<w:noBreakHyphen\/>|<w:softHyphen\/>/g)) {
    if (m[0] === '<w:tab/>') out += '\t';
    else if (m[0] === '<w:br/>' || m[0] === '<w:cr/>') out += '\n';
    else if (m[0] === '<w:noBreakHyphen/>') out += '‑';
    else if (m[0] === '<w:softHyphen/>') out += '­';
    else out += decodeXmlEntities(m[1]);
  }
  return out;
}

function independentMarkedUpAudit(markedUpDocx: Uint8Array): {
  acceptedParagraphs: string[];
  rejectedParagraphs: string[];
  trackedTagCount: number;
  insertedRunCount: number;
  deletedRunCount: number;
  visualViolations: string[];
} {
  const docXml = readDocumentXmlIndependent(markedUpDocx);
  const trackedTagCount =
    (docXml.match(/<w:(?:ins|del|moveFrom|moveTo|rPrChange|pPrChange)\b/g) ?? []).length;

  const acceptedParagraphs: string[] = [];
  const rejectedParagraphs: string[] = [];
  const visualViolations: string[] = [];
  let insertedRunCount = 0;
  let deletedRunCount = 0;

  for (const pXml of extractParagraphXmlsIndependent(docXml)) {
    const openEnd = pXml.indexOf('>') + 1;
    const pOpen = pXml.slice(0, openEnd);
    const paraMark = /\bpb:mark="(ins|del)"/.exec(pOpen)?.[1];

    let accText = '';
    let rejText = '';

    const runRegex = /<w:r(?=[ >/])[^>]*?(?:\/>|>.*?<\/w:r>)/gs;
    for (const m of pXml.matchAll(runRegex)) {
      const rXml = m[0];
      const rOpen = rXml.slice(0, rXml.indexOf('>') + 1);
      const rMark = /\bpb:mark="(ins|del)"/.exec(rOpen)?.[1];
      const rPr = /<w:rPr>.*?<\/w:rPr>/s.exec(rXml)?.[0] ?? '';
      const hasUnderline = /<w:u\b(?![^>]*w:val="(?:none|0|false|off)")/.test(rPr);
      const hasStrike = /<w:strike\b(?![^>]*w:val="(?:0|false|off|none)")/.test(rPr);
      const text = extractRunTextRaw(rXml);

      if (rMark === 'ins') {
        insertedRunCount++;
        if (text.length > 0 && (!hasUnderline || hasStrike)) {
          visualViolations.push(`Inserted run "${text}" missing <w:u> or has <w:strike/>`);
        }
        accText += text;
      } else if (rMark === 'del') {
        deletedRunCount++;
        if (text.length > 0 && (!hasStrike || hasUnderline)) {
          visualViolations.push(`Deleted run "${text}" missing <w:strike/> or has <w:u>`);
        }
        rejText += text;
      } else {
        accText += text;
        rejText += text;
      }
    }

    if (paraMark !== 'del') acceptedParagraphs.push(accText);
    if (paraMark !== 'ins') rejectedParagraphs.push(rejText);
  }

  return {
    acceptedParagraphs,
    rejectedParagraphs,
    trackedTagCount,
    insertedRunCount,
    deletedRunCount,
    visualViolations,
  };
}

function validateZipAndXmlWithSystemTools(docxBytes: Uint8Array, label: string): void {
  const dir = mkdtempSync(join(tmpdir(), `patbeam-filing-${label}-`));
  try {
    const filePath = join(dir, `${label}.docx`);
    writeFileSync(filePath, docxBytes);
    // 1. Real system `unzip -t` validates archive structure, headers, and CRCs.
    execFileSync('unzip', ['-t', '-q', filePath], { stdio: 'pipe' });

    // 2. Real system `xmllint --noout` validates every XML part inside the archive.
    const files = unzipSync(docxBytes);
    for (const [entryName, bytes] of Object.entries(files)) {
      if (!entryName.endsWith('.xml') && !entryName.endsWith('.rels')) continue;
      const xmlPath = join(dir, entryName.replace(/\//g, '__'));
      writeFileSync(xmlPath, bytes);
      execFileSync('xmllint', ['--noout', xmlPath], { stdio: 'pipe' });
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

function applyAttorneyEdits(
  baseDocx: Uint8Array,
  edits: { paraId: string; ops: ProposedParagraphChange['operations'] }[],
  acceptAfter: boolean,
): Uint8Array {
  const paras = new Map(readDocxParagraphs(baseDocx).map((p) => [p.paraId, p]));
  const changes: ProposedParagraphChange[] = edits.map((edit) => {
    const p = paras.get(edit.paraId);
    if (!p) throw new Error(`Missing paragraph ${edit.paraId}`);
    return { paraId: edit.paraId, baseTextHash: p.baseTextHash, operations: edit.ops };
  });
  const staged = proposeDocxChanges(baseDocx, changes, ATTORNEY, NOW);
  if (!staged.ok) throw new Error(`Failed to stage attorney edits: ${JSON.stringify(staged.refusals)}`);
  if (!acceptAfter) return staged.docx;
  const accepted = acceptDocxChanges(staged.docx, 'all');
  if (!accepted.ok) throw new Error(`Failed to accept attorney edits: ${JSON.stringify(accepted.refusals)}`);
  return accepted.docx;
}

function spliceDocumentXml(docxBytes: Uint8Array, mutator: (xml: string) => string): Uint8Array {
  const pkg = openDocx(docxBytes);
  const nextXml = mutator(pkg.documentXml);
  return writeZip(pkg.zip, new Map([[pkg.documentPath, encodeXmlPart(nextXml)]]));
}

function untouchedZipEntriesIdentical(before: Uint8Array, after: Uint8Array): boolean {
  const beforeEntries = new Map(readZip(before).entries.map((e) => [e.name, e]));
  const afterEntries = new Map(readZip(after).entries.map((e) => [e.name, e]));
  for (const [name, entryBefore] of beforeEntries) {
    if (name === DOCUMENT) continue;
    const entryAfter = afterEntries.get(name);
    if (!entryAfter) return false;
    if (!Buffer.from(entryBefore.localRecord).equals(Buffer.from(entryAfter.localRecord))) {
      return false;
    }
  }
  return true;
}

function cleanBaselineFromFixture(fixtureDocx: Uint8Array): Uint8Array {
  const res = rejectDocxChanges(fixtureDocx, 'all');
  if (!res.ok) throw new Error('Failed to create clean baseline');
  return res.docx;
}

// =============================================================================================
// 1. Staged-change gate tests + calibration
// =============================================================================================

describe('checkStagedChangeGate', () => {
  it('passes when zero agent changes are pending, even with pending human attorney tracked changes', () => {
    // Both fixtures already have Mara Keller's pending tracked changes in 0A000009.
    const result = checkStagedChangeGate([
      { path: 'claims.docx', docxBytes: CLAIMS_DOCX },
      { path: 'claims-with-comments.docx', docxBytes: CLAIMS_WITH_COMMENTS_DOCX },
    ]);
    expect(result).toEqual({ allowed: true, blockers: [] });
  });

  it('refuses when any file has >=1 pending agent change and reports exact changeId & paraId', () => {
    const claim1 = readDocxParagraphs(CLAIMS_DOCX).find((p) => p.paraId === CLAIM_1)!;
    const staged = proposeDocxChanges(
      CLAIMS_DOCX,
      [
        {
          paraId: CLAIM_1,
          baseTextHash: claim1.baseTextHash,
          operations: [{ kind: 'replace', targetText: 'wind turbine', newText: 'offshore wind turbine' }],
        },
      ],
      AGENT_CLAUDE,
      NOW,
    );
    expect(staged.ok).toBe(true);
    if (!staged.ok) return;

    const result = checkStagedChangeGate([
      { path: 'clean-claims.docx', docxBytes: CLAIMS_DOCX },
      { path: 'amended-claims.docx', docxBytes: staged.docx },
    ]);

    expect(result.allowed).toBe(false);
    if (result.allowed) return;
    expect(result.blockers.length).toBeGreaterThanOrEqual(1);
    expect(result.blockers[0]).toMatchObject({
      path: 'amended-claims.docx',
      changeId: staged.staged[0].revisionIds[0],
      paraId: CLAIM_1,
      author: AGENT_CLAUDE,
      kind: 'ins',
    });
    expect(result.blockers[0].text).toContain('offshore');

    // Accepting the agent change unlocks the gate even while Mara Keller's changes remain pending!
    const afterAccept = acceptDocxChanges(staged.docx, staged.staged[0].revisionIds);
    expect(afterAccept.ok).toBe(true);
    if (!afterAccept.ok) return;
    expect(
      checkStagedChangeGate([{ path: 'amended-claims.docx', docxBytes: afterAccept.docx }]),
    ).toEqual({ allowed: true, blockers: [] });
  });

  it('matches default agent authors case-insensitively with whitespace trimming (e.g. "PatBeam agent", " claude ")', () => {
    const claim1 = readDocxParagraphs(CLAIMS_DOCX).find((p) => p.paraId === CLAIM_1)!;
    for (const variant of ['claude', '  CLAUDE  ', 'PatBeam agent', 'PATBEAM AGENT', 'patbeam']) {
      const staged = proposeDocxChanges(
        CLAIMS_DOCX,
        [
          {
            paraId: CLAIM_1,
            baseTextHash: claim1.baseTextHash,
            operations: [{ kind: 'insert', targetText: 'comprising a housing (12)', newText: ' sealed', position: 'after' }],
          },
        ],
        variant,
        NOW,
      );
      expect(staged.ok).toBe(true);
      if (!staged.ok) continue;

      const gate = checkStagedChangeGate([{ path: 'claims.docx', docxBytes: staged.docx }]);
      expect(gate.allowed).toBe(false);
      if (!gate.allowed) {
        expect(gate.blockers).toHaveLength(1);
        expect(gate.blockers[0].author).toBe(variant);
        expect(gate.blockers[0].paraId).toBe(CLAIM_1);
      }
    }
  });

  it('blocks on non-text ("other") tracked changes authored by an agent (e.g. w:rPrChange)', () => {
    const withAgentFormatChange = spliceDocumentXml(CLAIMS_DOCX, (xml) =>
      xml.replace(
        '<w:rPr><w:b/><w:bCs/></w:rPr>',
        `<w:rPr><w:b/><w:bCs/><w:rPrChange w:id="999" w:author="Claude" w:date="${NOW}"><w:rPr/></w:rPrChange></w:rPr>`,
      ),
    );
    const gate = checkStagedChangeGate([{ path: 'claims.docx', docxBytes: withAgentFormatChange }]);
    expect(gate.allowed).toBe(false);
    if (!gate.allowed) {
      expect(gate.blockers).toHaveLength(1);
      expect(gate.blockers[0]).toMatchObject({
        path: 'claims.docx',
        changeId: '999',
        paraId: CLAIM_1,
        author: 'Claude',
        kind: 'other',
        element: 'w:rPrChange',
      });
    }
  });

  it('calibration: byte-level gate catches MCP-staged change when a naive UI-state gate is blind', () => {
    // Simulate a change staged directly onto the .docx bytes by an MCP tool while the DOCX review pane is closed.
    const uiStateStagedList: { path: string; changeId: string }[] = []; // Pane closed -> UI list is empty!
    const naiveUiGate = (uiList: readonly { path: string; changeId: string }[]) => ({
      allowed: uiList.length === 0,
    });

    const claim2 = readDocxParagraphs(CLAIMS_DOCX).find((p) => p.paraId === CLAIM_2)!;
    const mcpStaged = proposeDocxChanges(
      CLAIMS_DOCX,
      [
        {
          paraId: CLAIM_2,
          baseTextHash: claim2.baseTextHash,
          operations: [{ kind: 'delete', targetText: 'preferably ' }],
        },
      ],
      'PatBeam Agent',
      NOW,
    );
    expect(mcpStaged.ok).toBe(true);
    if (!mcpStaged.ok) return;

    // Calibration proof: naive UI-state gate wrongly allows filing...
    expect(naiveUiGate(uiStateStagedList).allowed).toBe(true);
    // ...while checkStagedChangeGate reads the .docx bytes directly and refuses!
    const realGate = checkStagedChangeGate([{ path: 'claims.docx', docxBytes: mcpStaged.docx }]);
    expect(realGate.allowed).toBe(false);
    if (!realGate.allowed) {
      expect(realGate.blockers[0].paraId).toBe(CLAIM_2);
      expect(realGate.blockers[0].kind).toBe('del');
    }
  });
});

// =============================================================================================
// 2. EPO filing pair builder + mandatory selfCheck + calibration
// =============================================================================================

describe('buildFilingPair and selfCheckMarkedUpPair', () => {
  it('refuses immediately if workingDocx has any pending agent-authored tracked change', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_DOCX);
    const claim1 = readDocxParagraphs(CLAIMS_DOCX).find((p) => p.paraId === CLAIM_1)!;
    const withAgentChange = proposeDocxChanges(
      CLAIMS_DOCX,
      [
        {
          paraId: CLAIM_1,
          baseTextHash: claim1.baseTextHash,
          operations: [{ kind: 'replace', targetText: 'remote station', newText: 'central monitoring station' }],
        },
      ],
      AGENT_CLAUDE,
      NOW,
    );
    expect(withAgentChange.ok).toBe(true);
    if (!withAgentChange.ok) return;

    const result = buildFilingPair(baseline, withAgentChange.docx, { workingPath: 'claims.docx' });
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.code).toBe('agent-changes-pending');
    if (result.code !== 'agent-changes-pending') return;
    expect(result.blockers.length).toBeGreaterThanOrEqual(1);
    expect(result.blockers[0].paraId).toBe(CLAIM_1);
    expect('cleanDocx' in result).toBe(false);
    expect('markedUpDocx' in result).toBe(false);
  });

  it('refuses cleanly if workingDocx has a non-text ("other") tracked change that cannot be auto-accepted', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_DOCX);
    const workingWithOther = spliceDocumentXml(CLAIMS_DOCX, (xml) =>
      xml.replace(
        '<w:rPr><w:b/><w:bCs/></w:rPr>',
        `<w:rPr><w:b/><w:bCs/><w:rPrChange w:id="888" w:author="${ATTORNEY}" w:date="${NOW}"><w:rPr/></w:rPrChange></w:rPr>`,
      ),
    );
    const result = buildFilingPair(baseline, workingWithOther);
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.code).toBe('unsupported-tracked-changes');
    expect(result.message).toMatch(/Word/i);
  });

  it('satisfies the EPO pair law over diverse generated amendment sets on real fixtures (including unzip -t & xmllint)', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_DOCX);
    const baselineTexts = readDocxParagraphs(baseline).map((p) => p.baseText);

    const scenarios: { name: string; buildWorking: () => Uint8Array }[] = [
      {
        name: 'zero-change identity (baseline === working, preserves pre-existing hyperlink underline in 0A000008)',
        buildWorking: () => baseline,
      },
      {
        name: 'pending human attorney tracked changes only (claims.docx as-is)',
        buildWorking: () => CLAIMS_DOCX,
      },
      {
        name: 'short deletions of 1-5 characters ("16", ",", "a ", "5 ")',
        buildWorking: () =>
          applyAttorneyEdits(
            baseline,
            [
              {
                paraId: CLAIM_1,
                ops: [
                  { kind: 'delete', targetText: ' (16)' }, // 5 chars
                  { kind: 'replace', targetText: 'for a wind', newText: 'for wind' }, // deletes "a " (2 chars)
                ],
              },
              {
                paraId: CLAIM_3_DE,
                ops: [
                  { kind: 'delete', targetText: '5 ' }, // 2 chars
                  { kind: 'delete', targetText: '.' }, // 1 char
                ],
              },
            ],
            false, // keep as human tracked changes so clean copy must accept them
          ),
      },
      {
        name: 'multi-paragraph insertions, replacements across bold/italic/superscript runs, XML entities & table cell',
        buildWorking: () =>
          applyAttorneyEdits(
            CLAIMS_DOCX,
            [
              {
                paraId: CLAIM_1,
                ops: [
                  {
                    kind: 'replace',
                    targetText: 'strain gauge (14) arranged in the housing (12), and a controller',
                    newText: 'optical strain gauge (14) hermetically sealed inside the housing (12), and a digital controller',
                  },
                ],
              },
              {
                paraId: CLAIM_2,
                ops: [
                  {
                    kind: 'replace',
                    targetText: 'grade <5>,\tpreferably anodised.',
                    newText: 'grade <7> & "marine",\tpreferably double-anodised.',
                  },
                ],
              },
              {
                paraId: CLAIM_3_DE,
                ops: [{ kind: 'replace', targetText: '20 mm2 aufweist', newText: '25 mm2 besitzt' }],
              },
              {
                paraId: CLAIM_WITH_HYPERLINK,
                ops: [{ kind: 'replace', targetText: 'operating at 20', newText: 'operating continuously at 25' }],
              },
              {
                paraId: TABLE_CELL_DESC,
                ops: [{ kind: 'replace', targetText: 'housing of the sensor assembly', newText: 'sealed housing of the sensor assembly' }],
              },
            ],
            true,
          ),
      },
      {
        name: 'added claim paragraph + deleted claim paragraph + deleted paragraph after table',
        buildWorking: () => {
          const edited = applyAttorneyEdits(
            CLAIMS_DOCX,
            [
              {
                paraId: CLAIM_1,
                ops: [{ kind: 'insert', targetText: 'remote station.', newText: ' via encrypted radio', position: 'before' }],
              },
            ],
            true,
          );
          return spliceDocumentXml(edited, (xml) => {
            // 1. Delete CLAIM_4 (0A000005)
            let next = xml.replace(/<w:p\b[^>]*w14:paraId="0A000005"[^>]*>.*?<\/w:p>/s, '');
            // 2. Delete PARA_AFTER_TABLE (0A00000F) — right after </w:tbl>!
            next = next.replace(/<w:p\b[^>]*w14:paraId="0A00000F"[^>]*>.*?<\/w:p>/s, '');
            // 3. Add a brand new claim paragraph after CLAIM_4B (0A000007)
            const newClaim =
              '<w:p w14:paraId="0B000099" w14:textId="77777777">' +
              '<w:pPr><w:pStyle w:val="ListParagraph"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>' +
              '<w:r><w:t>A method of operating the sensor assembly (10) according to any preceding claim.</w:t></w:r>' +
              '</w:p>';
            next = next.replace(
              /(<w:p\b[^>]*w14:paraId="0A000007"[^>]*>.*?<\/w:p>)/s,
              `$1${newClaim}`,
            );
            return next;
          });
        },
      },
      {
        name: 'entire paragraph text deleted (leaving an empty paragraph) + insertion into empty paragraph',
        buildWorking: () =>
          applyAttorneyEdits(
            baseline,
            [
              {
                paraId: CLAIM_4A,
                ops: [{ kind: 'delete' }],
              },
              {
                paraId: '0A000015', // self-closing empty paragraph!
                ops: [{ kind: 'insert', newText: 'Inserted closing note.' }],
              },
            ],
            true,
          ),
      },
    ];

    for (const scenario of scenarios) {
      const working = scenario.buildWorking();
      const result = buildFilingPair(baseline, working);
      expect(result.ok, `Scenario "${scenario.name}" failed: ${result.ok ? '' : result.message}`).toBe(true);
      if (!result.ok) continue;

      expect(result.selfCheckPassed).toBe(true);

      // Clean copy has zero tracked changes and matches expected clean texts.
      const cleanParagraphs = readDocxParagraphs(result.cleanDocx);
      expect(cleanParagraphs.every((p) => p.trackedChanges.length === 0)).toBe(true);
      const cleanTexts = cleanParagraphs.map((p) => p.baseText);

      // Independent audit (zero shared code with filing/pair.ts):
      const audit = independentMarkedUpAudit(result.markedUpDocx);
      expect(audit.trackedTagCount, `${scenario.name}: marked-up has tracked tags`).toBe(0);
      expect(audit.visualViolations, `${scenario.name}: visual violations`).toEqual([]);
      expect(audit.acceptedParagraphs, `${scenario.name}: accept(markedUp) !== clean`).toEqual(cleanTexts);
      expect(audit.rejectedParagraphs, `${scenario.name}: reject(markedUp) !== baseline`).toEqual(baselineTexts);

      // Public extractors agree identically.
      expect(extractAcceptedTextFromMarkedUp(result.markedUpDocx)).toEqual(cleanTexts);
      expect(extractRejectedTextFromMarkedUp(result.markedUpDocx)).toEqual(baselineTexts);

      // Untouched ZIP entries stay byte-for-byte identical.
      expect(untouchedZipEntriesIdentical(result.cleanDocx, result.markedUpDocx)).toBe(true);

      // System `unzip -t` and `xmllint --noout` pass on BOTH generated .docx files.
      validateZipAndXmlWithSystemTools(result.cleanDocx, 'clean');
      validateZipAndXmlWithSystemTools(result.markedUpDocx, 'markedup');
    }
  });

  it('satisfies the pair law across 15 generated random amendment sets on claims.docx', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_DOCX);
    const baselineParas = readDocxParagraphs(baseline);
    const baselineTexts = baselineParas.map((p) => p.baseText);

    // Editable non-unsupported paragraphs in claims.docx with unique w14:paraId.
    const editableParas = baselineParas.filter(
      (p) => !p.unsupportedReason && p.paraIdSource === 'w14' && p.baseText.trim().length > 8,
    );

    // Deterministic LCG PRNG so failures are 100% reproducible.
    let state = 0x12345678;
    const nextInt = (max: number): number => {
      state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
      return state % max;
    };

    const insertSnippets = [
      ' hermetically',
      ' (22)',
      ' according to claim 1',
      ' & sealed',
      ' <10 µm>',
      ' at 50 Hz',
    ];

    for (let seed = 0; seed < 15; seed++) {
      const edits: { paraId: string; ops: ProposedParagraphChange['operations'] }[] = [];
      const count = 1 + nextInt(Math.min(4, editableParas.length));
      const chosen = new Set<number>();
      while (chosen.size < count) chosen.add(nextInt(editableParas.length));

      for (const idx of chosen) {
        const para = editableParas[idx];
        const words = para.baseText.split(' ').filter((w) => w.length > 0);
        if (words.length < 3) continue;

        // Pick a unique word-span target inside the paragraph.
        const startWord = nextInt(words.length - 1);
        const span = 1 + nextInt(Math.min(3, words.length - startWord));
        const target = words.slice(startWord, startWord + span).join(' ');
        if (
          para.baseText.indexOf(target) === -1 ||
          para.baseText.indexOf(target, para.baseText.indexOf(target) + 1) !== -1
        ) {
          continue;
        }

        const mode = nextInt(3);
        if (mode === 0) {
          // Insert
          edits.push({
            paraId: para.paraId,
            ops: [{ kind: 'insert', targetText: target, newText: insertSnippets[nextInt(insertSnippets.length)], position: nextInt(2) === 0 ? 'after' : 'before' }],
          });
        } else if (mode === 1) {
          // Delete (often short 1-5 chars or multi-word)
          edits.push({
            paraId: para.paraId,
            ops: [{ kind: 'delete', targetText: target }],
          });
        } else {
          // Replace
          const replacement = `${words[startWord]}${insertSnippets[nextInt(insertSnippets.length)]}`;
          edits.push({
            paraId: para.paraId,
            ops: [{ kind: 'replace', targetText: target, newText: replacement }],
          });
        }
      }

      if (edits.length === 0) continue;
      // Half the seeds leave attorney tracked changes pending, half accept them first.
      const working = applyAttorneyEdits(baseline, edits, seed % 2 === 0);
      const result = buildFilingPair(baseline, working);
      expect(result.ok, `Generated seed ${seed} failed: ${result.ok ? '' : result.message}`).toBe(true);
      if (!result.ok) continue;

      const cleanTexts = readDocxParagraphs(result.cleanDocx).map((p) => p.baseText);
      const audit = independentMarkedUpAudit(result.markedUpDocx);
      expect(audit.trackedTagCount).toBe(0);
      expect(audit.visualViolations).toEqual([]);
      expect(audit.acceptedParagraphs).toEqual(cleanTexts);
      expect(audit.rejectedParagraphs).toEqual(baselineTexts);

      // Validate a subset with real unzip -t + xmllint to keep runtime crisp while verifying structure.
      if (seed < 4) {
        validateZipAndXmlWithSystemTools(result.cleanDocx, `gen-clean-${seed}`);
        validateZipAndXmlWithSystemTools(result.markedUpDocx, `gen-marked-${seed}`);
      }
    }
  });

  it('works cleanly on claims-with-comments.docx (streamed zip with data descriptors & comments part)', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_WITH_COMMENTS_DOCX);
    const result = buildFilingPair(baseline, CLAIMS_WITH_COMMENTS_DOCX);
    expect(result.ok).toBe(true);
    if (!result.ok) return;

    expect(result.stats.changedParagraphs).toBe(1);
    expect(result.stats.insertedRuns).toBeGreaterThanOrEqual(1);
    expect(result.stats.deletedRuns).toBeGreaterThanOrEqual(1);
    validateZipAndXmlWithSystemTools(result.cleanDocx, 'commented-clean');
    validateZipAndXmlWithSystemTools(result.markedUpDocx, 'commented-markedup');
  });

  it('calibration (ADR 0002 Ticket 8): a buggy builder that drops deletions < 6 chars MUST fail selfCheck', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_DOCX);
    // Delete " (16)" (5 chars) and "a " (2 chars) from Claim 1.
    const working = applyAttorneyEdits(
      baseline,
      [
        {
          paraId: CLAIM_1,
          ops: [
            { kind: 'delete', targetText: ' (16)' }, // 5 chars (< 6)
            { kind: 'replace', targetText: 'for a wind', newText: 'for wind' }, // deletes "a " (2 chars < 6)
          ],
        },
      ],
      true,
    );

    const validPair = buildFilingPair(baseline, working);
    expect(validPair.ok).toBe(true);
    if (!validPair.ok) return;

    // Simulate a buggy builder that drops every deleted run shorter than 6 characters!
    const buggyMarkedUp = spliceDocumentXml(validPair.markedUpDocx, (xml) =>
      xml.replace(/<w:r\b[^>]*pb:mark="del"[^>]*>.*?<\/w:r>/gs, (runXml) => {
        const text = extractRunTextRaw(runXml);
        return text.length < 6 ? '' : runXml;
      }),
    );

    // Self-check MUST reject the buggy marked-up copy!
    const check = selfCheckMarkedUpPair(baseline, validPair.cleanDocx, buggyMarkedUp);
    expect(check.ok).toBe(false);
    if (!check.ok) {
      expect(check.mismatches.some((m) => m.direction === 'reject-vs-baseline')).toBe(true);
    }

    // Independent audit also catches the discrepancy!
    const audit = independentMarkedUpAudit(buggyMarkedUp);
    expect(audit.rejectedParagraphs).not.toEqual(readDocxParagraphs(baseline).map((p) => p.baseText));
  });

  it('calibration: a buggy builder that omits <w:u> on an inserted run or leaves <w:ins> MUST fail selfCheck', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_DOCX);
    const validPair = buildFilingPair(baseline, CLAIMS_DOCX);
    expect(validPair.ok).toBe(true);
    if (!validPair.ok) return;

    // Bug 1: strips <w:u w:val="single"/> from the pb:mark="ins" run while keeping pb:mark="ins".
    const missingUnderline = spliceDocumentXml(validPair.markedUpDocx, (xml) => {
      const updated = xml.replace(
        /(<w:r\b[^>]*pb:mark="ins"[^>]*>.*?)<w:u w:val="single"\/>(.*?<\/w:r>)/s,
        '$1$2',
      );
      expect(updated).not.toBe(xml);
      return updated;
    });
    const check1 = selfCheckMarkedUpPair(baseline, validPair.cleanDocx, missingUnderline);
    expect(check1.ok).toBe(false);
    if (!check1.ok) {
      expect(check1.mismatches.some((m) => m.direction === 'markup-invariant')).toBe(true);
    }

    // Bug 2: leaves a Word <w:ins> tracked change in markedUpDocx.
    const check2 = selfCheckMarkedUpPair(baseline, validPair.cleanDocx, CLAIMS_DOCX);
    expect(check2.ok).toBe(false);
    if (!check2.ok) {
      expect(check2.mismatches.some((m) => m.direction === 'markup-invariant')).toBe(true);
    }
  });
});

// =============================================================================================
// 3. PDF-vs-DOCX verification tests
// =============================================================================================

describe('verifyPdfAgainstDocx and verifyPdfText', () => {
  function simulateWordPdfText(docxBytes: Uint8Array): string {
    const paragraphs = readDocxParagraphs(docxBytes)
      .map((p) => p.baseText)
      .filter((t) => t.trim().length > 0);

    // Wrap lines realistically, inject soft hyphenation, NBSP, CRLF, and page breaks with page numbers.
    const wrapped = paragraphs.map((text, idx) => {
      // Simulate a line-wrapped hyphenated word in Claim 1 ("assembly" -> "assem-\nbly")
      let out = idx === 1 ? text.replace('assembly', 'assem-\nbly').replace('wind turbine', 'wind\u00a0turbine') : text;
      // Simulate NFD decomposed umlaut on German claim ("Gehäuse" -> "Geha\u0308use")
      if (idx === 3) out = out.normalize('NFD');
      // Wrap at ~50 chars
      out = out.replace(/(.{45,60}?)\s+/g, '$1\r\n');
      return out;
    });

    // Insert realistic page breaks and isolated page numbers between pages.
    return [
      wrapped.slice(0, 6).join('\r\n\r\n') + '\r\n\r\n1',
      wrapped.slice(6, 12).join('\r\n\r\n') + '\r\n\r\n- 2 -',
      wrapped.slice(12).join('\r\n\r\n') + '\r\n\r\nPage 3 of 3',
    ].join('\f\r\n');
  }

  it('passes on realistic PDF text extracted from both cleanDocx and markedUpDocx (including line wraps, hyphenation, NFD, page numbers, and table numbers)', () => {
    const baseline = cleanBaselineFromFixture(CLAIMS_DOCX);
    const pair = buildFilingPair(baseline, CLAIMS_DOCX);
    expect(pair.ok).toBe(true);
    if (!pair.ok) return;

    const expectedNonEmptyCount = readDocxParagraphs(pair.cleanDocx).filter(
      (p) => p.baseText.trim().length > 0,
    ).length;
    const cleanPdfText = simulateWordPdfText(pair.cleanDocx);
    const cleanResult = verifyPdfAgainstDocx(cleanPdfText, pair.cleanDocx);
    expect(cleanResult.ok).toBe(true);
    if (cleanResult.ok) {
      expect(cleanResult.matchedParagraphs).toBe(expectedNonEmptyCount);
    }

    const markedUpPdfText = simulateWordPdfText(pair.markedUpDocx);
    const markedUpResult = verifyPdfAgainstDocx(markedUpPdfText, pair.markedUpDocx);
    expect(markedUpResult.ok).toBe(true);
  });

  it('preserves real hyphenated compound words wrapped across a PDF line break', () => {
    const paragraphs = [
      { paraId: 'P1', index: 0, text: 'A high-precision sensor assembly for an offshore wind-turbine.' },
    ];
    const pdfText = 'A high-\nprecision sensor assem-\nbly for an offshore wind-\nturbine.';
    expect(verifyPdfText(pdfText, paragraphs)).toEqual({ ok: true, matchedParagraphs: 1 });
  });

  it('fails and names the exact paraId & 1-based paragraphIndex when a single word is changed', () => {
    const clean = acceptDocxChanges(CLAIMS_DOCX, 'all');
    expect(clean.ok).toBe(true);
    if (!clean.ok) return;

    const pdfText = simulateWordPdfText(clean.docx).replace('anodised.', 'galvanised.');
    const result = verifyPdfAgainstDocx(pdfText, clean.docx);

    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.mismatches).toHaveLength(1);
    expect(result.mismatches[0]).toMatchObject({
      paraId: CLAIM_2,
      paragraphIndex: 3,
      kind: 'changed',
    });
    expect(result.mismatches[0].expectedSnippet).toContain('anodised.');
    expect(result.mismatches[0].actualSnippet).toContain('galvanised.');
  });

  it('fails and names the exact paragraph when a single word is deleted', () => {
    const clean = acceptDocxChanges(CLAIMS_DOCX, 'all');
    expect(clean.ok).toBe(true);
    if (!clean.ok) return;

    const pdfText = simulateWordPdfText(clean.docx).replace('wind\u00a0turbine,', 'turbine,');
    const result = verifyPdfAgainstDocx(pdfText, clean.docx);

    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.mismatches).toHaveLength(1);
    expect(result.mismatches[0]).toMatchObject({
      paraId: CLAIM_1,
      paragraphIndex: 2,
      kind: 'missing',
    });
    expect(result.mismatches[0].expectedSnippet).toContain('wind');
  });

  it('fails and names the exact paragraph when a single extra word is added', () => {
    const clean = acceptDocxChanges(CLAIMS_DOCX, 'all');
    expect(clean.ok).toBe(true);
    if (!clean.ok) return;

    const pdfText = simulateWordPdfText(clean.docx).replace('further comprising:', 'further optionally comprising:');
    const result = verifyPdfAgainstDocx(pdfText, clean.docx);

    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.mismatches).toHaveLength(1);
    expect(result.mismatches[0]).toMatchObject({
      paraId: CLAIM_4,
      paragraphIndex: 5,
      kind: 'extra',
    });
    expect(result.mismatches[0].actualSnippet).toContain('optionally');
  });

  it('fails when an entire paragraph or a numeric table cell ("10") is omitted, and never ignores a stray number inside text', () => {
    const clean = acceptDocxChanges(CLAIMS_DOCX, 'all');
    expect(clean.ok).toBe(true);
    if (!clean.ok) return;

    // 1. Omitted paragraph CLAIM_4A ("a temperature sensor (18); and")
    const missingParaPdf = simulateWordPdfText(clean.docx).replace('a temperature sensor (18); and', '');
    const res1 = verifyPdfAgainstDocx(missingParaPdf, clean.docx);
    expect(res1.ok).toBe(false);
    if (!res1.ok) {
      expect(res1.mismatches[0]).toMatchObject({
        paraId: CLAIM_4A,
        paragraphIndex: 6,
        kind: 'missing',
      });
    }

    // 2. Omitted table cell "10" (0A00000B) MUST be caught (proving page-number stripping never eats real numbers).
    const missingCellPdf = simulateWordPdfText(clean.docx).replace(/\r\n\r\n10\r\n\r\n/, '\r\n\r\n');
    const res2 = verifyPdfAgainstDocx(missingCellPdf, clean.docx);
    expect(res2.ok).toBe(false);
    if (!res2.ok) {
      expect(res2.mismatches[0]).toMatchObject({
        paraId: '0A00000B',
        paragraphIndex: 11,
        kind: 'missing',
      });
    }

    // 3. Stray number added inside a claim paragraph MUST be caught.
    const basePdf = simulateWordPdfText(clean.docx);
    const strayNumPdf = basePdf.replace(/claim(\s+)1(\s+)or(\s+)2,/, 'claim$11 99$2or$32,');
    expect(strayNumPdf).not.toBe(basePdf);
    const res3 = verifyPdfAgainstDocx(strayNumPdf, clean.docx);
    expect(res3.ok).toBe(false);
    if (!res3.ok) {
      expect(res3.mismatches[0]).toMatchObject({
        paraId: CLAIM_4,
        paragraphIndex: 5,
        kind: 'extra',
      });
    }
  });
});
