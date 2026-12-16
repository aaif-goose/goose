import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  listWorkspaceDocuments,
  readWorkspaceDocument,
  resolveScopedDocumentPath,
} from './workspaceDocuments';

describe('workspaceDocuments', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await fs.mkdtemp(path.join(os.tmpdir(), 'patbeam-docs-'));
  });

  afterEach(async () => {
    await fs.rm(tmpDir, { recursive: true, force: true });
  });

  it('lists craft documents inside root and outputs/ sorted newest first', async () => {
    await fs.mkdir(path.join(tmpDir, 'outputs'), { recursive: true });
    await fs.mkdir(path.join(tmpDir, 'node_modules'), { recursive: true });

    const mdPath = path.join(tmpDir, 'notes.md');
    const pdfPath = path.join(tmpDir, 'outputs', 'report.pdf');
    await fs.writeFile(mdPath, '# Notes\nhello', 'utf8');
    await fs.writeFile(pdfPath, '%PDF-1.4\n', 'utf8');
    await fs.writeFile(path.join(tmpDir, 'ignored.exe'), 'nope', 'utf8');
    await fs.writeFile(path.join(tmpDir, 'node_modules', 'hidden.md'), 'skip', 'utf8');

    const now = Date.now() / 1000;
    await fs.utimes(mdPath, now - 60, now - 60);
    await fs.utimes(pdfPath, now, now);

    const files = await listWorkspaceDocuments(tmpDir);
    expect(files.map((f) => f.relativePath)).toEqual(['outputs/report.pdf', 'notes.md']);
    expect(files[0].kind).toBe('pdf');
    expect(files[1].kind).toBe('markdown');
  });

  it('rejects path traversal outside the workspace directory', async () => {
    const outsideFile = path.join(os.tmpdir(), `outside-${Date.now()}.md`);
    await fs.writeFile(outsideFile, 'secret', 'utf8');
    try {
      await expect(resolveScopedDocumentPath(tmpDir, outsideFile)).rejects.toThrow(
        /Access denied/i
      );
      await expect(
        resolveScopedDocumentPath(tmpDir, path.relative(tmpDir, outsideFile))
      ).rejects.toThrow(/Access denied/i);
    } finally {
      await fs.rm(outsideFile, { force: true });
    }
  });

  it('reads markdown and pdf workspace documents cleanly', async () => {
    const mdPath = path.join(tmpDir, 'claim-chart.md');
    await fs.writeFile(mdPath, '# Claim 1\nElement A', 'utf8');
    const mdDoc = await readWorkspaceDocument(tmpDir, 'claim-chart.md');
    expect(mdDoc.kind).toBe('markdown');
    expect(mdDoc.text).toContain('Element A');

    const pdfPath = path.join(tmpDir, 'office-action.pdf');
    await fs.writeFile(pdfPath, Buffer.from('%PDF-1.4\n'));
    const pdfDoc = await readWorkspaceDocument(tmpDir, pdfPath);
    expect(pdfDoc.kind).toBe('pdf');
    expect(pdfDoc.base64).toBe(Buffer.from('%PDF-1.4\n').toString('base64'));
  });
});
