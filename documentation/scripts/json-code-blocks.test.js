const { test } = require('node:test');
const assert = require('node:assert');
const fs = require('node:fs');
const path = require('node:path');

const DOCS_ROOT = path.join(__dirname, '..', 'docs');
const FENCE = /^(\s*)(`{3,}|~{3,})([^`\s]*)\s*$/;

function markdownFiles(dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) return markdownFiles(full);
    return entry.name.endsWith('.md') || entry.name.endsWith('.mdx') ? [full] : [];
  });
}

function jsonBlocks(source) {
  const lines = source.split('\n');
  const blocks = [];
  let i = 0;
  while (i < lines.length) {
    const open = FENCE.exec(lines[i]);
    if (!open) {
      i += 1;
      continue;
    }
    const [, , fence, lang] = open;
    const start = i + 2;
    const body = [];
    i += 1;
    while (i < lines.length) {
      const close = FENCE.exec(lines[i]);
      if (close && close[2][0] === fence[0] && close[2].length >= fence.length && !close[3]) break;
      body.push(lines[i]);
      i += 1;
    }
    if (lang.toLowerCase() === 'json') blocks.push({ start, body: body.join('\n') });
    i += 1;
  }
  return blocks;
}

test('JSON code blocks in documentation are valid JSON', () => {
  const failures = [];
  for (const file of markdownFiles(DOCS_ROOT)) {
    for (const block of jsonBlocks(fs.readFileSync(file, 'utf8'))) {
      try {
        JSON.parse(block.body);
      } catch (error) {
        failures.push(`${path.relative(DOCS_ROOT, file)}:${block.start}: ${error.message}`);
      }
    }
  }
  assert.deepStrictEqual(failures, []);
});
