import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const mockOpenPath = vi.hoisted(() => vi.fn().mockResolvedValue(''));
const mockRegisterSchemesAsPrivileged = vi.hoisted(() => vi.fn());
const mockProtocolHandle = vi.hoisted(() => vi.fn());
const mockPartitionProtocolHandle = vi.hoisted(() => vi.fn());

vi.mock('electron', () => ({
  protocol: {
    registerSchemesAsPrivileged: mockRegisterSchemesAsPrivileged,
    handle: mockProtocolHandle,
  },
  session: {
    defaultSession: {},
    fromPartition: () => ({
      protocol: {
        handle: mockPartitionProtocolHandle,
      },
    }),
  },
  shell: {
    openPath: mockOpenPath,
  },
}));

import {
  MATTER_FILE_SCHEME,
  authorizeMatterFolder,
  clearAuthorizedMatterFolders,
  getMatterFileUrl,
  handleMatterFileRequest,
  listMatterFiles,
  openMatterFileExternal,
  parseByteRange,
  readMatterFileBytes,
  readMatterTextFile,
  registerMatterFileProtocol,
  registerMatterFileScheme,
} from './matterFiles';

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await fs.mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

beforeEach(() => {
  clearAuthorizedMatterFolders();
  mockOpenPath.mockClear();
  mockRegisterSchemesAsPrivileged.mockClear();
  mockProtocolHandle.mockClear();
  mockPartitionProtocolHandle.mockClear();
});

afterEach(async () => {
  clearAuthorizedMatterFolders();
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    await fs.rm(dir, { recursive: true, force: true });
  }
});

describe('matterFiles streaming protocol & confinement', () => {
  it('registers privileged patbeam-file scheme and protocol handlers', () => {
    registerMatterFileScheme();
    expect(mockRegisterSchemesAsPrivileged).toHaveBeenCalledWith([
      expect.objectContaining({
        scheme: MATTER_FILE_SCHEME,
        privileges: expect.objectContaining({
          standard: true,
          secure: true,
          supportFetchAPI: true,
          stream: true,
        }),
      }),
    ]);

    registerMatterFileProtocol();
    expect(mockProtocolHandle).toHaveBeenCalledWith(MATTER_FILE_SCHEME, handleMatterFileRequest);
    expect(mockPartitionProtocolHandle).toHaveBeenCalledWith(
      MATTER_FILE_SCHEME,
      handleMatterFileRequest
    );
  });

  it('serves 200 OK full responses and 206 Partial Content Range slices accurately', async () => {
    const matterDir = await makeTempDir('patbeam-range-');
    const payload = new Uint8Array(64);
    for (let i = 0; i < payload.length; i++) {
      payload[i] = i + 32;
    }
    await fs.mkdir(path.join(matterDir, 'prior art'), { recursive: true });
    await fs.writeFile(path.join(matterDir, 'prior art', 'D1 #2.pdf'), payload);

    const fileUrl = await getMatterFileUrl(matterDir, 'prior art/D1 #2.pdf');
    expect(fileUrl.startsWith(`${MATTER_FILE_SCHEME}://`)).toBe(true);

    // Full 200 OK response
    const fullRes = await handleMatterFileRequest(new globalThis.Request(fileUrl));
    expect(fullRes.status).toBe(200);
    expect(fullRes.headers.get('accept-ranges')).toBe('bytes');
    expect(fullRes.headers.get('content-type')).toBe('application/pdf');
    expect(fullRes.headers.get('content-length')).toBe('64');
    const fullBytes = new Uint8Array(await fullRes.arrayBuffer());
    expect(fullBytes).toEqual(payload);

    // Explicit Range: bytes=10-25
    const sliceRes = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, { headers: { Range: 'bytes=10-25' } })
    );
    expect(sliceRes.status).toBe(206);
    expect(sliceRes.headers.get('accept-ranges')).toBe('bytes');
    expect(sliceRes.headers.get('content-type')).toBe('application/pdf');
    expect(sliceRes.headers.get('content-range')).toBe('bytes 10-25/64');
    expect(sliceRes.headers.get('content-length')).toBe('16');
    const sliceBytes = new Uint8Array(await sliceRes.arrayBuffer());
    expect(sliceBytes).toEqual(payload.slice(10, 26));

    // Open-ended Range: bytes=50-
    const openEndRes = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, { headers: { Range: 'bytes=50-' } })
    );
    expect(openEndRes.status).toBe(206);
    expect(openEndRes.headers.get('content-range')).toBe('bytes 50-63/64');
    expect(openEndRes.headers.get('content-length')).toBe('14');
    expect(new Uint8Array(await openEndRes.arrayBuffer())).toEqual(payload.slice(50));

    // Suffix Range: bytes=-8
    const suffixRes = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, { headers: { Range: 'bytes=-8' } })
    );
    expect(suffixRes.status).toBe(206);
    expect(suffixRes.headers.get('content-range')).toBe('bytes 56-63/64');
    expect(suffixRes.headers.get('content-length')).toBe('8');
    expect(new Uint8Array(await suffixRes.arrayBuffer())).toEqual(payload.slice(56));

    // Clamped Range end past EOF: bytes=60-999
    const clampedRes = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, { headers: { Range: 'bytes=60-999' } })
    );
    expect(clampedRes.status).toBe(206);
    expect(clampedRes.headers.get('content-range')).toBe('bytes 60-63/64');
    expect(new Uint8Array(await clampedRes.arrayBuffer())).toEqual(payload.slice(60));

    // HEAD request returns headers with empty body
    const headRes = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, { method: 'HEAD' })
    );
    expect(headRes.status).toBe(200);
    expect(headRes.headers.get('accept-ranges')).toBe('bytes');
    expect(headRes.headers.get('content-length')).toBe('64');
    expect((await headRes.arrayBuffer()).byteLength).toBe(0);

    // Unsatisfiable Range returns 416
    const badRangeRes = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, { headers: { Range: 'bytes=100-120' } })
    );
    expect(badRangeRes.status).toBe(416);
    expect(badRangeRes.headers.get('content-range')).toBe('bytes */64');
  });

  it('returns 403 for traversal, outside-folder symlinks, .patbeam metadata, and unauthorized tokens', async () => {
    const parentDir = await makeTempDir('patbeam-confinement-');
    const matterDir = path.join(parentDir, 'matter');
    const outsideFile = path.join(parentDir, 'secret.pdf');

    await fs.mkdir(path.join(matterDir, '.patbeam'), { recursive: true });
    await fs.writeFile(outsideFile, '%PDF-1.7 secret outside file');
    await fs.writeFile(path.join(matterDir, '.patbeam', 'matter.json'), '{"id":"secret"}');
    await fs.writeFile(path.join(matterDir, 'ok.pdf'), '%PDF-1.7 inside');

    // Escaping symlink and symlink into .patbeam
    await fs.symlink(outsideFile, path.join(matterDir, 'escape-link.pdf'));
    await fs.symlink(
      path.join(matterDir, '.patbeam', 'matter.json'),
      path.join(matterDir, 'meta-link.json')
    );

    const { baseUrl } = await authorizeMatterFolder(matterDir);

    const forbiddenRequests: Array<{ label: string; req: globalThis.Request }> = [
      {
        label: 'raw dot-dot traversal',
        req: {
          url: `${baseUrl}/../secret.pdf`,
          method: 'GET',
          headers: new globalThis.Headers(),
        } as globalThis.Request,
      },
      {
        label: 'raw nested dot-dot traversal',
        req: {
          url: `${baseUrl}/sub/../../secret.pdf`,
          method: 'GET',
          headers: new globalThis.Headers(),
        } as globalThis.Request,
      },
      {
        label: 'encoded dot-dot traversal',
        req: {
          url: `${baseUrl}/%2e%2e/secret.pdf`,
          method: 'GET',
          headers: new globalThis.Headers(),
        } as globalThis.Request,
      },
      {
        label: 'encoded backslash traversal',
        req: new globalThis.Request(`${baseUrl}/%2e%2e%5csecret.pdf`),
      },
      {
        label: 'internal .patbeam metadata',
        req: new globalThis.Request(`${baseUrl}/.patbeam/matter.json`),
      },
      {
        label: 'symlink escaping matter folder',
        req: new globalThis.Request(`${baseUrl}/escape-link.pdf`),
      },
      {
        label: 'symlink into .patbeam metadata',
        req: new globalThis.Request(`${baseUrl}/meta-link.json`),
      },
      {
        label: 'unauthorized folder token',
        req: new globalThis.Request(`${MATTER_FILE_SCHEME}://deadbeef00000000/ok.pdf`),
      },
    ];

    for (const { label, req } of forbiddenRequests) {
      const response = await handleMatterFileRequest(req);
      expect(response.status, `Expected 403 for ${label}`).toBe(403);
    }

    // WHATWG Request normalizes /../secret.pdf to /secret.pdf inside the matter folder (404, never leaks parentDir/secret.pdf)
    const normalizedTraversal = await handleMatterFileRequest(
      new globalThis.Request(`${baseUrl}/../secret.pdf`)
    );
    expect(normalizedTraversal.status).toBe(404);

    // Missing file inside authorized folder returns 404
    const missingRes = await handleMatterFileRequest(
      new globalThis.Request(`${baseUrl}/missing.pdf`)
    );
    expect(missingRes.status).toBe(404);

    // Valid file inside authorized folder returns 200
    const okRes = await handleMatterFileRequest(new globalThis.Request(`${baseUrl}/ok.pdf`));
    expect(okRes.status).toBe(200);
    expect(await okRes.text()).toBe('%PDF-1.7 inside');
  });

  it('answers a CORS preflight and gives the CORS headers with a Range slice', async () => {
    const matterDir = await makeTempDir('patbeam-cors-');
    const payload = new Uint8Array(4096);
    for (let i = 0; i < payload.length; i++) {
      payload[i] = (i * 7) % 251;
    }
    await fs.writeFile(path.join(matterDir, 'EP1234567.pdf'), payload);
    const fileUrl = await getMatterFileUrl(matterDir, 'EP1234567.pdf');

    const expectCorsHeaders = (response: Response) => {
      expect(response.headers.get('access-control-allow-origin')).toBe('*');
      const methods = response.headers.get('access-control-allow-methods') ?? '';
      expect(methods.split(/,\s*/)).toEqual(expect.arrayContaining(['GET', 'HEAD', 'OPTIONS']));
      const allowed = response.headers.get('access-control-allow-headers') ?? '';
      expect(allowed.split(/,\s*/)).toContain('Range');
      const exposed = response.headers.get('access-control-expose-headers') ?? '';
      expect(exposed.split(/,\s*/)).toEqual(
        expect.arrayContaining(['Accept-Ranges', 'Content-Range', 'Content-Length'])
      );
    };

    // The preflight that a browser sends before a cross-origin GET with a Range header.
    const preflight = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, {
        method: 'OPTIONS',
        headers: {
          Origin: 'http://localhost:5173',
          'Access-Control-Request-Method': 'GET',
          'Access-Control-Request-Headers': 'range',
        },
      })
    );
    expect(preflight.status).toBe(204);
    expect((await preflight.arrayBuffer()).byteLength).toBe(0);
    expectCorsHeaders(preflight);

    const slice = await handleMatterFileRequest(
      new globalThis.Request(fileUrl, {
        headers: { Origin: 'http://localhost:5173', Range: 'bytes=0-1023' },
      })
    );
    expect(slice.status).toBe(206);
    expect(slice.headers.get('content-range')).toBe('bytes 0-1023/4096');
    expect(slice.headers.get('content-length')).toBe('1024');
    expect(slice.headers.get('accept-ranges')).toBe('bytes');
    expectCorsHeaders(slice);
    expect(new Uint8Array(await slice.arrayBuffer())).toEqual(payload.slice(0, 1024));

    // A full answer and an error answer have the headers too: the renderer can read the status.
    expectCorsHeaders(await handleMatterFileRequest(new globalThis.Request(fileUrl)));
    const missing = await handleMatterFileRequest(
      new globalThis.Request(fileUrl.replace('EP1234567.pdf', 'missing.pdf'))
    );
    expect(missing.status).toBe(404);
    expectCorsHeaders(missing);
  });

  it('gives 403 to a preflight and to a GET for an unauthorized token or a traversal', async () => {
    const parentDir = await makeTempDir('patbeam-cors-denied-');
    const matterDir = path.join(parentDir, 'matter');
    await fs.mkdir(matterDir);
    await fs.writeFile(path.join(parentDir, 'secret.pdf'), '%PDF-1.7 secret outside file');
    await fs.writeFile(path.join(matterDir, 'ok.pdf'), '%PDF-1.7 inside');
    const { baseUrl } = await authorizeMatterFolder(matterDir);

    const rawRequest = (url: string, method: string) =>
      ({ url, method, headers: new globalThis.Headers() }) as globalThis.Request;

    for (const method of ['OPTIONS', 'GET']) {
      const denied = [
        rawRequest(`${MATTER_FILE_SCHEME}://deadbeef00000000/ok.pdf`, method),
        rawRequest(`${baseUrl}/../secret.pdf`, method),
        rawRequest(`${baseUrl}/%2e%2e/secret.pdf`, method),
      ];
      for (const request of denied) {
        const response = await handleMatterFileRequest(request);
        expect(response.status, `Expected 403 for ${method} ${request.url}`).toBe(403);
        expect(await response.text()).not.toContain('secret outside file');
      }
    }

    // The same folder with its token answers the preflight.
    const allowed = await handleMatterFileRequest(rawRequest(`${baseUrl}/ok.pdf`, 'OPTIONS'));
    expect(allowed.status).toBe(204);
  });

  it('lists matter files cleanly while ignoring .patbeam, node_modules, .git, Office temp files, and escaping symlinks', async () => {
    const parentDir = await makeTempDir('patbeam-list-');
    const matterDir = path.join(parentDir, 'matter');
    const outsideFile = path.join(parentDir, 'outside.pdf');

    await fs.mkdir(path.join(matterDir, '.patbeam', 'jobs'), { recursive: true });
    await fs.mkdir(path.join(matterDir, 'node_modules', 'pkg'), { recursive: true });
    await fs.mkdir(path.join(matterDir, '.git'), { recursive: true });
    await fs.mkdir(path.join(matterDir, 'claims'), { recursive: true });

    await fs.writeFile(outsideFile, '%PDF-1.7 outside');
    await fs.writeFile(path.join(matterDir, '.patbeam', 'matter.json'), '{}');
    await fs.writeFile(path.join(matterDir, 'node_modules', 'pkg', 'index.js'), '');
    await fs.writeFile(path.join(matterDir, '.git', 'HEAD'), 'ref: refs/heads/main');
    await fs.writeFile(path.join(matterDir, '.DS_Store'), 'mac');
    await fs.writeFile(path.join(matterDir, '~$Claims.docx'), 'lock');
    await fs.writeFile(path.join(matterDir, 'Communication.pdf'), '%PDF-1.7');
    await fs.writeFile(path.join(matterDir, 'claims', 'Claims.docx'), 'docx-bytes');
    await fs.writeFile(path.join(matterDir, 'notes.md'), '# Notes');
    await fs.writeFile(path.join(matterDir, 'fig1.png'), 'png-bytes');
    await fs.writeFile(path.join(matterDir, 'data.csv'), 'a,b');
    await fs.symlink(outsideFile, path.join(matterDir, 'outside-link.pdf'));

    const files = await listMatterFiles(matterDir);
    expect(files.map((f) => ({ path: f.path, kind: f.kind }))).toEqual([
      { path: 'claims/Claims.docx', kind: 'docx' },
      { path: 'Communication.pdf', kind: 'pdf' },
      { path: 'data.csv', kind: 'other' },
      { path: 'fig1.png', kind: 'image' },
      { path: 'notes.md', kind: 'markdown' },
    ]);
  });

  it('enforces confinement on readFileBytes, readTextFile, and openInExternalApp', async () => {
    const parentDir = await makeTempDir('patbeam-ipc-ops-');
    const matterDir = path.join(parentDir, 'matter');
    const outsideFile = path.join(parentDir, 'secret.txt');

    await fs.mkdir(path.join(matterDir, '.patbeam'), { recursive: true });
    await fs.writeFile(outsideFile, 'top-secret');
    await fs.writeFile(path.join(matterDir, '.patbeam', 'matter.json'), '{"internal":true}');
    await fs.writeFile(path.join(matterDir, 'memo.md'), 'Hello claims');
    await fs.symlink(outsideFile, path.join(matterDir, 'link.txt'));

    const bytes = await readMatterFileBytes(matterDir, 'memo.md');
    expect(bytes).toBeInstanceOf(Uint8Array);
    expect(new TextDecoder().decode(bytes)).toBe('Hello claims');

    const text = await readMatterTextFile(matterDir, 'memo.md');
    expect(text).toBe('Hello claims');

    const openOk = await openMatterFileExternal(matterDir, 'memo.md');
    expect(openOk).toEqual({ ok: true });
    expect(mockOpenPath).toHaveBeenCalledWith(await fs.realpath(path.join(matterDir, 'memo.md')));

    await expect(readMatterFileBytes(matterDir, '../secret.txt')).rejects.toThrow();
    await expect(readMatterTextFile(matterDir, '.patbeam/matter.json')).rejects.toThrow();
    await expect(readMatterTextFile(matterDir, 'link.txt')).rejects.toThrow();

    mockOpenPath.mockClear();
    const openDenied = await openMatterFileExternal(matterDir, '../secret.txt');
    expect(openDenied.ok).toBe(false);
    expect(mockOpenPath).not.toHaveBeenCalled();
  });

  it('validates parseByteRange edge cases', () => {
    expect(parseByteRange(null, 100)).toBeNull();
    expect(parseByteRange('bytes=0-0', 100)).toEqual({ start: 0, end: 0 });
    expect(parseByteRange('bytes=10-5', 100)).toBe('invalid');
    expect(parseByteRange('bytes=100-105', 100)).toBe('invalid');
    expect(parseByteRange('bytes=0-10, 20-30', 100)).toBe('invalid');
    expect(parseByteRange('items=0-10', 100)).toBe('invalid');
    expect(parseByteRange('bytes=0-10', 0)).toBe('invalid');
    expect(parseByteRange('bytes=-0', 100)).toBe('invalid');
    expect(parseByteRange('bytes=-200', 50)).toEqual({ start: 0, end: 49 });
  });
});
