// Measures "Suggest passages" on real cases: sends one question per case and writes a sheet for the attorney.
//   node scripts/measure-suggestions.mjs <cases folder> <output folder> [--ask <goose-acp binary> <provider id>]
// Each folder in the cases folder has one PDF (the application as filed) and one .docx (the claims with tracked
// changes). Without --ask, nothing leaves the computer: the script writes the questions and reads saved answers.
import { spawn } from 'node:child_process';
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { buildRedlineModel, checkBasis, describeBasisPlace, requestBasisSuggestions } from '@patbeam/craft';
import { Document, HeadingLevel, Packer, PageOrientation, Paragraph, Table, TableCell, TableRow, TextRun, WidthType } from 'docx';
import { computeSha256, getPdfTexts } from '../dist/pdf-passages.js';

const [casesDir, outDir, flag, binary, providerId] = process.argv.slice(2);
if (!casesDir || !outDir || (flag && (flag !== '--ask' || !binary || !providerId))) {
  console.error('Usage: measure-suggestions.mjs <cases folder> <output folder> [--ask <goose-acp binary> <provider id>]');
  process.exit(2);
}

function startServer() {
  const child = spawn(binary, [], { stdio: ['pipe', 'pipe', 'inherit'] });
  const waiting = new Map();
  let lastId = 0;
  createInterface({ input: child.stdout }).on('line', (line) => {
    const message = JSON.parse(line);
    const request = message.method === undefined ? waiting.get(message.id) : undefined;
    if (!request) return;
    waiting.delete(message.id);
    if (message.error) request.reject(new Error(JSON.stringify(message.error)));
    else request.resolve(message.result);
  });
  const fail = (error) => {
    for (const { reject } of waiting.values()) reject(error);
    waiting.clear();
  };
  child.on('error', fail);
  child.on('exit', (code) => fail(new Error(`The server stopped (${code})`)));
  const call = (method, params) =>
    new Promise((resolve, reject) => {
      lastId += 1;
      waiting.set(lastId, { resolve, reject });
      child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: lastId, method, params })}\n`);
    });
  return { call, stop: () => child.kill() };
}

async function readCase(name) {
  const dir = path.join(casesDir, name);
  const files = (await readdir(dir)).filter((file) => !/^[.~]/.test(file));
  const [pdf, docx] = [/\.pdf$/i, /\.docx$/i].map((type) => {
    const found = files.filter((file) => type.test(file));
    if (found.length !== 1) throw new Error(`${dir} must have one PDF and one .docx`);
    return path.join(dir, found[0]);
  });
  const bytes = await readFile(pdf);
  const sha256 = computeSha256(bytes);
  const pages = await getPdfTexts(pdf, bytes, sha256);
  const source = { markedSha256: sha256, sha256, text: { kind: 'pdf', pages: pages.map((text, at) => ({ sheet: at + 1, text })) } };
  const model = buildRedlineModel(await readFile(docx));
  const result = checkBasis(model, source);
  if (!result.ok) throw new Error(`${name}: ${result.reason}`);
  const request = requestBasisSuggestions(model, source, result);
  if (!request) throw new Error(`${name}: no row needs a suggestion`);
  return { name, request, items: new Map(result.items.map((item) => [item.key, item])) };
}

/** An answer counts only for the exact question, and each question is sent once. */
async function answerFor({ name, request }, server) {
  const questionSha256 = computeSha256(Buffer.from(`${request.instructions}\n${request.text}`));
  await writeFile(path.join(outDir, `${name}.question.txt`), `${request.instructions}\n\n${request.text}\n`);
  const file = path.join(outDir, `${name}.answer.json`);
  const saved = await readFile(file, 'utf8').then(JSON.parse, () => undefined);
  if (saved?.questionSha256 === questionSha256) return saved;
  if (!server) return undefined;
  const start = performance.now();
  const reply = await server.call('_goose/unstable/providers/question/ask', {
    providerId,
    instructions: request.instructions,
    text: request.text,
  });
  const answer = { questionSha256, seconds: Math.round((performance.now() - start) / 100) / 10, ...reply };
  await writeFile(file, `${JSON.stringify(answer, null, 2)}\n`);
  return answer;
}

const quoteOf = (place) => place.parts.map((part) => part.quote).join(' … ');

/** One line of the sheet for each thing that the attorney can judge. */
function linesOf({ items }, { suggestions, unanswered }) {
  const lineFor = (key, line) => ({ claim: items.get(key).claim, added: items.get(key).text, phrase: items.get(key).phrase, ...line });
  return [
    ...suggestions.flatMap((suggestion) => {
      const { key, kind } = suggestion;
      if (kind === 'options') {
        return suggestion.options.map(({ place, meaning, weakPoint }, at) =>
          lineFor(key, { kind: `Option ${at + 1}`, place: describeBasisPlace(place), quote: quoteOf(place), text: meaning, weakPoint: weakPoint ?? 'None seen' })
        );
      }
      if (kind === 'note') {
        const { place, text } = suggestion.note;
        return [lineFor(key, { kind: 'Note on "Same words"', place: describeBasisPlace(place), quote: quoteOf(place), text })];
      }
      return kind === 'no-passage' ? [lineFor(key, { kind: 'No passage', text: suggestion.reason })] : [];
    }),
    ...unanswered.map((key) => lineFor(key, { kind: 'No usable answer' })),
  ];
}

const cell = (paragraphs, width, options = {}) =>
  new TableCell({
    width: { size: width, type: WidthType.PERCENTAGE },
    margins: { top: 60, bottom: 60, left: 80, right: 80 },
    children: paragraphs.map((runs) => new Paragraph({ children: runs.map((run) => new TextRun({ size: 17, ...run })) })),
    ...options,
  });
const COLUMNS = [
  ['Claim and added text', 21],
  ['What AI suggests', 41],
  ['Would you cite it? For a note or "No passage": is it right? (yes / partly / no)', 13],
  ['Is the weak point correct? (yes / no)', 10],
  ['Better passage or comment', 15],
];

function sheetTable(lines) {
  const header = new TableRow({
    tableHeader: true,
    children: COLUMNS.map(([text, width]) => cell([[{ text, bold: true }]], width, { shading: { fill: 'E8ECF0' } })),
  });
  const rows = lines.map(
    ({ claim, added, phrase, kind, place, quote, text, weakPoint }) =>
      new TableRow({
        cantSplit: true,
        children: [
          cell([[{ text: claim === undefined ? '' : `Claim ${claim}`, bold: true }], [{ text: added }], ...(phrase === added ? [] : [[{ text: `In the claim: ${phrase}`, color: '666666' }]])], COLUMNS[0][1]),
          cell(
            [
              [{ text: place ? `${kind}: ${place}` : kind, bold: true }],
              ...(quote ? [[{ text: quote, italics: true }]] : []),
              ...(text ? [[{ text }]] : []),
              ...(weakPoint ? [[{ text: 'Weak point: ', bold: true }, { text: weakPoint }]] : []),
            ],
            COLUMNS[1][1]
          ),
          ...COLUMNS.slice(2).map(([, width]) => cell([[{ text: '' }]], width)),
        ],
      })
  );
  return new Table({ width: { size: 100, type: WidthType.PERCENTAGE }, rows: [header, ...rows] });
}

async function writeSheet(cases) {
  const intro = [
    'AI wrote these suggestions. They are not a legal assessment. PatBeam checked that each quote is in the application as filed.',
    'Please judge each row. "Partly" means that the passage helps, but that you would cite it only together with another one.',
  ];
  const document = new Document({
    sections: [
      {
        properties: { page: { size: { orientation: PageOrientation.LANDSCAPE, width: 11906, height: 16838 }, margin: { top: 720, bottom: 720, left: 720, right: 720 } } },
        children: [
          new Paragraph({ text: 'Suggested passages: sheet for the attorney', heading: HeadingLevel.HEADING_1 }),
          ...intro.map((text) => new Paragraph({ text, spacing: { after: 120 } })),
          ...cases.flatMap(({ name, lines }) => [
            new Paragraph({ text: name, heading: HeadingLevel.HEADING_2, spacing: { before: 300, after: 120 } }),
            sheetTable(lines),
          ]),
        ],
      },
    ],
  });
  await writeFile(path.join(outDir, 'Sheet for the attorney.docx'), await Packer.toBuffer(document));
}

await mkdir(outDir, { recursive: true });
const names = (await readdir(casesDir, { withFileTypes: true })).filter((entry) => entry.isDirectory() && !entry.name.startsWith('.')).map((entry) => entry.name);
const cases = await Promise.all(names.sort().map(readCase));
const server = flag ? startServer() : undefined;
let failed = false;
try {
  await server?.call('initialize', { protocolVersion: 1, clientCapabilities: {} });
  const answers = await Promise.allSettled(cases.map((item) => answerFor(item, server)));
  const read = [];
  for (const [at, { status, value: answer, reason }] of answers.entries()) {
    const { name, request, items } = cases[at];
    if (status === 'rejected') {
      failed = true;
      console.error(`${name}: ${reason.message}`);
      continue;
    }
    if (!answer) {
      console.log(`${name}: question written, ${request.text.length} characters, not sent`);
      continue;
    }
    const suggested = request.read(answer.answer);
    if (!suggested.ok) {
      failed = true;
      console.error(`${name}: ${suggested.reason}`);
      continue;
    }
    const count = (kind) => suggested.suggestions.filter((suggestion) => suggestion.kind === kind).length;
    const options = suggested.suggestions.flatMap((suggestion) => (suggestion.kind === 'options' ? suggestion.options : []));
    read.push({
      name,
      lines: linesOf(cases[at], suggested),
      counts: {
        case: name,
        seconds: answer.seconds,
        'open rows': [...items.values()].filter(({ result }) => result === 'different-context' || result === 'not-found').length,
        'with options': count('options'),
        options: options.length,
        'no passage': count('no-passage'),
        notes: count('note'),
        'no note': count('no-note'),
        unanswered: suggested.unanswered.length,
        'false quotes': suggested.falseQuotes,
      },
    });
  }
  if (read.length > 0) {
    console.table(read.map(({ counts }) => counts));
    await writeFile(path.join(outDir, 'results.json'), `${JSON.stringify(read, null, 2)}\n`);
    await writeSheet(read);
  }
} finally {
  server?.stop();
}
process.exitCode = failed ? 1 : 0;
