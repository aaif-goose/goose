import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { formatOfficeToolResult } from './office-bridge.js';
import { createPatBeamMcpServer } from './server.js';

const tempDirs: string[] = [];

async function makeTempDir(): Promise<string> {
  const dir = await mkdtemp(path.join(os.tmpdir(), 'patbeam-mcp-test-'));
  tempDirs.push(dir);
  return dir;
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) await rm(dir, { recursive: true, force: true });
  }
});

describe('patbeam-mcp server', () => {
  it('registers all 39 office tools plus 12 local craft tools without DPMA keys', () => {
    const { tools } = createPatBeamMcpServer({ env: {} });
    const names = new Set(tools.map((t) => t.name));

    expect(tools.length).toBe(52);
    expect(names.has('search_patents')).toBe(true);
    expect(names.has('get_claims')).toBe(true);
    expect(names.has('get_patent_image')).toBe(true);
    expect(names.has('examiner_baseline')).toBe(true);
    expect(names.has('search_npl')).toBe(true);
    expect(names.has('read_docx')).toBe(true);
    expect(names.has('read_pdf')).toBe(true);
    expect(names.has('write_docx')).toBe(true);
    expect(names.has('propose_docx_changes')).toBe(true);
    expect(names.has('init_matter_workspace')).toBe(true);
    expect(names.has('patent_office_status')).toBe(true);
    expect(names.has('find_passage')).toBe(true);
    expect(names.has('read_annotation')).toBe(true);
    expect(names.has('check_basis')).toBe(true);
    expect(names.has('offer_response_packages')).toBe(true);
    expect(names.has('offer_filing_plans')).toBe(true);
    expect(names.has('offer_grant_packages')).toBe(true);
    expect(names.has('offer_defence_packages')).toBe(true);
    expect(names.has('search_dpma_register')).toBe(false);
  });

  it('registers DPMA tools automatically when DPMA credentials are present', () => {
    const { tools } = createPatBeamMcpServer({
      env: {
        DPMA_CONNECT_PLUS_USERNAME: 'firm-user',
        DPMA_CONNECT_PLUS_PASSWORD: 'secret-password',
      },
    });
    const names = new Set(tools.map((t) => t.name));
    expect(tools.length).toBe(55);
    expect(names.has('search_dpma_register')).toBe(true);
    expect(names.has('get_dpma_register_record')).toBe(true);
    expect(names.has('get_dpma_search_syntax')).toBe(true);
  });

  it('reports key presence booleans without ever leaking secret values', async () => {
    const { tools } = createPatBeamMcpServer({
      env: {
        EPO_CLIENT_ID: 'SECRET_EPO_ID_VALUE',
        EPO_CLIENT_SECRET: 'SECRET_EPO_SECRET_VALUE',
      },
    });
    const statusTool = tools.find((t) => t.name === 'patent_office_status')!;
    const res = await statusTool.call({});
    const text = res.content[0].type === 'text' ? res.content[0].text : '';
    const parsed = JSON.parse(text);

    expect(parsed.epo_ops.configured).toBe(true);
    expect(parsed.uspto_odp.configured).toBe(false);
    expect(text).not.toContain('SECRET_EPO_ID_VALUE');
    expect(text).not.toContain('SECRET_EPO_SECRET_VALUE');
  });

  it('writes and reads back a structured patent .docx with claims and tables', async () => {
    const dir = await makeTempDir();
    const outPath = path.join(dir, 'outputs', 'OA_Response.docx');
    const { tools } = createPatBeamMcpServer({ env: {} });
    const writeTool = tools.find((t) => t.name === 'write_docx')!;
    const readTool = tools.find((t) => t.name === 'read_docx')!;

    const writeRes = await writeTool.call({
      file_path: outPath,
      title: 'Response pursuant to Art. 94(3) EPC',
      subtitle: 'Matter EP-2026-0142',
      disclaimer: true,
      markdown: [
        '## Claim Amendments',
        '1. A solid-state electrolyte comprising a **lithium garnet** separator and a 2-8 nm Li3BO3 interlayer.',
        '',
        '## Comparison vs. D1 (EP3477840B1)',
        '| Element | D1 Disclosure | Status |',
        '|---|---|---|',
        '| 1a. Garnet separator | Col. 4, l. 12-19 | Disclosed |',
        '| 1b. Li3BO3 interlayer | Not found | Missing |',
      ].join('\n'),
    });
    expect(writeRes.isError).toBeUndefined();

    const readRes = await readTool.call({ file_path: outPath });
    expect(readRes.isError).toBeUndefined();
    const text = readRes.content[0].type === 'text' ? readRes.content[0].text : '';
    const parsed = JSON.parse(text);
    expect(parsed.text).toContain('Response pursuant to Art. 94(3) EPC');
    expect(parsed.text).toContain('Li3BO3 interlayer');
    expect(parsed.text).toContain('EP3477840B1');
    expect(parsed.text).toContain('not constitute legal advice');
  });

  it('initializes a matter folder non-destructively without overwriting existing notes.md', async () => {
    const dir = await makeTempDir();
    const { tools } = createPatBeamMcpServer({ env: {} });
    const initTool = tools.find((t) => t.name === 'init_matter_workspace')!;

    const first = await initTool.call({
      directory: dir,
      matter_name: 'EP-2026-0142',
      kind: 'office-action',
    });
    expect(first.isError).toBeUndefined();
    const notesPath = path.join(dir, 'notes.md');
    expect(await readFile(notesPath, 'utf8')).toContain('## Examiner Rejections');

    await writeFile(notesPath, '# Attorney custom notes\nKeep me intact.\n', 'utf8');
    const second = await initTool.call({
      directory: dir,
      matter_name: 'EP-2026-0142',
      kind: 'office-action',
    });
    const parsed = JSON.parse(second.content[0].type === 'text' ? second.content[0].text : '{}');
    expect(parsed.created_notes).toBe(false);
    expect(await readFile(notesPath, 'utf8')).toContain('Keep me intact.');
  });

  it('extracts base64 PNG figures from get_patent_image into MCP image blocks', () => {
    const res = formatOfficeToolResult('get_patent_image', {
      publication: 'EP3477840B1',
      totalFigures: 1,
      figures: [{ page: 9, format: 'png', mimeType: 'image/png', data: 'iVBORw0KGgo=' }],
    });

    expect(res.content.length).toBe(2);
    expect(res.content[0].type).toBe('text');
    expect(res.content[1]).toEqual({
      type: 'image',
      data: 'iVBORw0KGgo=',
      mimeType: 'image/png',
    });
    const metaText = res.content[0].type === 'text' ? res.content[0].text : '';
    expect(metaText).not.toContain('iVBORw0KGgo=');
    expect(metaText).toContain('"imageAttached":true');
  });
});
