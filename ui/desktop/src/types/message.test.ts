import { describe, expect, it } from 'vitest';
import {
  ATTACHMENT_META,
  attachmentsFromMessage,
  createUserMessage,
  fileUriToPath,
  pathToFileUri,
} from './message';

describe('pathToFileUri', () => {
  it('encodes POSIX, Windows and UNC paths', () => {
    expect(pathToFileUri('/workspace/report.pdf')).toBe('file:///workspace/report.pdf');
    expect(pathToFileUri('/workspace/my notes.txt')).toBe('file:///workspace/my%20notes.txt');
    expect(pathToFileUri('C:\\Users\\me\\my notes.txt')).toBe('file:///C:/Users/me/my%20notes.txt');
    expect(pathToFileUri('\\\\server\\share\\a b.txt')).toBe('file://server/share/a%20b.txt');
  });

  it('keeps literal POSIX backslashes inside a file name', () => {
    expect(pathToFileUri('/tmp/a\\b.txt')).toBe('file:///tmp/a%5Cb.txt');
  });
});

describe('fileUriToPath', () => {
  it('round-trips POSIX and Windows paths', () => {
    expect(fileUriToPath('file:///workspace/my%20notes.txt')).toBe('/workspace/my notes.txt');
    expect(fileUriToPath('file:///C:/Users/me/my%20notes.txt')).toBe('C:/Users/me/my notes.txt');
  });

  it('keeps the UNC authority so network-share paths round-trip', () => {
    expect(fileUriToPath('file://server/share/notes.txt')).toBe('//server/share/notes.txt');
    expect(pathToFileUri(fileUriToPath('file://server/share/notes.txt'))).toBe(
      'file://server/share/notes.txt'
    );
  });
});

describe('attachmentsFromMessage', () => {
  it('recovers attachment path, name and mime type from a message', () => {
    const message = createUserMessage(
      'read this',
      [],
      [{ path: '/workspace/report.pdf', name: 'report.pdf', mimeType: 'application/pdf' }]
    );

    expect(attachmentsFromMessage(message)).toEqual([
      { path: '/workspace/report.pdf', name: 'report.pdf', mimeType: 'application/pdf' },
    ]);
  });
});

describe('createUserMessage', () => {
  it('sends attachments as marked resource_link blocks', () => {
    const message = createUserMessage(
      'read this',
      [],
      [{ path: '/workspace/report.pdf', name: 'report.pdf', mimeType: 'application/pdf' }]
    );

    expect(message.content).toEqual([
      { type: 'text', text: 'read this' },
      {
        type: 'resource_link',
        uri: 'file:///workspace/report.pdf',
        name: 'report.pdf',
        mimeType: 'application/pdf',
        _meta: { ...ATTACHMENT_META },
      },
    ]);
  });

  it('keeps typed paths as plain text', () => {
    const message = createUserMessage('/workspace/report.pdf', []);

    expect(message.content).toEqual([{ type: 'text', text: '/workspace/report.pdf' }]);
  });
});
