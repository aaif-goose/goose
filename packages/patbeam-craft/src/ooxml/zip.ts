import { deflateSync, inflateSync } from 'fflate';

import { DocxFormatError } from './errors.js';

const LOCAL_SIGNATURE = 0x04034b50;
const CENTRAL_SIGNATURE = 0x02014b50;
const END_SIGNATURE = 0x06054b50;
const DESCRIPTOR_SIGNATURE = 0x08074b50;
const ZIP64_LOCATOR_SIGNATURE = 0x07064b50;

const FLAG_ENCRYPTED = 0x0001;
const FLAG_DATA_DESCRIPTOR = 0x0008;
const FLAG_UTF8 = 0x0800;

const METHOD_STORED = 0;
const METHOD_DEFLATE = 8;

export interface ZipEntry {
  readonly name: string;
  readonly method: number;
  readonly crc32: number;
  readonly compressedSize: number;
  readonly uncompressedSize: number;
  /** The compressed bytes exactly as they are in the archive. */
  readonly payload: Uint8Array;
  /** The local header, the payload and the data descriptor, exactly as they are in the archive. */
  readonly localRecord: Uint8Array;
  /** The central directory record, exactly as it is in the archive. */
  readonly centralRecord: Uint8Array;
}

export interface ZipArchive {
  readonly entries: readonly ZipEntry[];
  readonly comment: Uint8Array;
}

function view(bytes: Uint8Array): DataView {
  return new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
}

function findEndRecord(bytes: Uint8Array, data: DataView): number {
  const lowest = Math.max(0, bytes.length - 22 - 0xffff);
  for (let at = bytes.length - 22; at >= lowest; at--) {
    if (data.getUint32(at, true) === END_SIGNATURE && at + 22 + data.getUint16(at + 20, true) === bytes.length) {
      return at;
    }
  }
  throw new DocxFormatError('Not a zip file: the end record is missing.');
}

export function readZip(bytes: Uint8Array): ZipArchive {
  if (bytes.length < 22) throw new DocxFormatError('Not a zip file: it is too short.');
  const data = view(bytes);
  const end = findEndRecord(bytes, data);
  const count = data.getUint16(end + 10, true);
  const directoryOffset = data.getUint32(end + 16, true);
  const isZip64 =
    count === 0xffff ||
    directoryOffset === 0xffffffff ||
    (end >= 20 && data.getUint32(end - 20, true) === ZIP64_LOCATOR_SIGNATURE);
  if (isZip64) throw new DocxFormatError('Zip64 archives are not supported.');
  if (data.getUint16(end + 4, true) !== 0 || data.getUint16(end + 8, true) !== count) {
    throw new DocxFormatError('Multi-disk zip archives are not supported.');
  }

  const decoder = new TextDecoder('utf-8');
  const entries: ZipEntry[] = [];
  const names = new Set<string>();
  let at = directoryOffset;
  for (let i = 0; i < count; i++) {
    if (at + 46 > bytes.length || data.getUint32(at, true) !== CENTRAL_SIGNATURE) {
      throw new DocxFormatError('The zip directory is damaged.');
    }
    const flags = data.getUint16(at + 8, true);
    const method = data.getUint16(at + 10, true);
    const crc32 = data.getUint32(at + 16, true);
    const compressedSize = data.getUint32(at + 20, true);
    const uncompressedSize = data.getUint32(at + 24, true);
    const nameLength = data.getUint16(at + 28, true);
    const recordLength = 46 + nameLength + data.getUint16(at + 30, true) + data.getUint16(at + 32, true);
    const localOffset = data.getUint32(at + 42, true);
    const name = decoder.decode(bytes.subarray(at + 46, at + 46 + nameLength));
    if (flags & FLAG_ENCRYPTED) throw new DocxFormatError(`The zip entry "${name}" is encrypted.`);
    if (names.has(name)) throw new DocxFormatError(`The zip has two entries named "${name}".`);
    names.add(name);

    if (localOffset + 30 > bytes.length || data.getUint32(localOffset, true) !== LOCAL_SIGNATURE) {
      throw new DocxFormatError(`The zip entry "${name}" has no local header.`);
    }
    const payloadStart =
      localOffset + 30 + data.getUint16(localOffset + 26, true) + data.getUint16(localOffset + 28, true);
    const payloadEnd = payloadStart + compressedSize;
    let recordEnd = payloadEnd;
    if (payloadEnd + (flags & FLAG_DATA_DESCRIPTOR ? 12 : 0) > bytes.length) {
      throw new DocxFormatError(`The zip entry "${name}" is cut off.`);
    }
    if (flags & FLAG_DATA_DESCRIPTOR) {
      // The descriptor's signature is optional, so the CRC decides which form this is.
      if (data.getUint32(payloadEnd, true) === DESCRIPTOR_SIGNATURE && data.getUint32(payloadEnd + 4, true) === crc32) {
        recordEnd += 16;
      } else if (data.getUint32(payloadEnd, true) === crc32) {
        recordEnd += 12;
      } else {
        throw new DocxFormatError(`The zip entry "${name}" has a damaged data descriptor.`);
      }
    }
    if (recordEnd > bytes.length) throw new DocxFormatError(`The zip entry "${name}" is cut off.`);

    entries.push({
      name,
      method,
      crc32,
      compressedSize,
      uncompressedSize,
      payload: bytes.subarray(payloadStart, payloadEnd),
      localRecord: bytes.subarray(localOffset, recordEnd),
      centralRecord: bytes.subarray(at, at + recordLength),
    });
    at += recordLength;
  }

  return { entries, comment: bytes.subarray(end + 22) };
}

export function zipEntryData(entry: ZipEntry): Uint8Array {
  let data: Uint8Array;
  if (entry.method === METHOD_STORED) {
    data = entry.payload.slice();
  } else if (entry.method === METHOD_DEFLATE) {
    try {
      data = inflateSync(entry.payload, { out: new Uint8Array(entry.uncompressedSize) });
    } catch {
      throw new DocxFormatError(`The zip entry "${entry.name}" cannot be decompressed.`);
    }
  } else {
    throw new DocxFormatError(`The zip entry "${entry.name}" uses compression method ${entry.method}.`);
  }
  if (data.length !== entry.uncompressedSize || crc32(data) !== entry.crc32) {
    throw new DocxFormatError(`The zip entry "${entry.name}" fails its checksum.`);
  }
  return data;
}

export function readZipEntry(archive: ZipArchive, name: string): Uint8Array | undefined {
  const entry = archive.entries.find((candidate) => candidate.name === name);
  return entry ? zipEntryData(entry) : undefined;
}

interface WrittenEntry {
  local: Uint8Array;
  central: Uint8Array;
}

function freshEntry(name: string, content: Uint8Array, replaced: ZipEntry | undefined): WrittenEntry {
  const nameBytes = replaced
    ? replaced.centralRecord.subarray(46, 46 + view(replaced.centralRecord).getUint16(28, true))
    : new TextEncoder().encode(name);
  const deflated = deflateSync(content, { level: 6 });
  const method = deflated.length < content.length ? METHOD_DEFLATE : METHOD_STORED;
  const payload = method === METHOD_DEFLATE ? deflated : content;
  const old = replaced ? view(replaced.centralRecord) : undefined;
  const flags = old ? old.getUint16(8, true) & FLAG_UTF8 : nameBytes.length === name.length ? 0 : FLAG_UTF8;
  // A new entry gets the first DOS date, so the same input always gives the same archive.
  const time = old ? old.getUint16(12, true) : 0;
  const date = old ? old.getUint16(14, true) : 0x0021;
  const checksum = crc32(content);

  const local = new Uint8Array(30 + nameBytes.length + payload.length);
  const localView = view(local);
  localView.setUint32(0, LOCAL_SIGNATURE, true);
  localView.setUint16(4, 20, true);
  localView.setUint16(6, flags, true);
  localView.setUint16(8, method, true);
  localView.setUint16(10, time, true);
  localView.setUint16(12, date, true);
  localView.setUint32(14, checksum, true);
  localView.setUint32(18, payload.length, true);
  localView.setUint32(22, content.length, true);
  localView.setUint16(26, nameBytes.length, true);
  local.set(nameBytes, 30);
  local.set(payload, 30 + nameBytes.length);

  const central = new Uint8Array(46 + nameBytes.length);
  const centralView = view(central);
  centralView.setUint32(0, CENTRAL_SIGNATURE, true);
  centralView.setUint16(4, old ? old.getUint16(4, true) : 20, true);
  centralView.setUint16(6, 20, true);
  centralView.setUint16(8, flags, true);
  centralView.setUint16(10, method, true);
  centralView.setUint16(12, time, true);
  centralView.setUint16(14, date, true);
  centralView.setUint32(16, checksum, true);
  centralView.setUint32(20, payload.length, true);
  centralView.setUint32(24, content.length, true);
  centralView.setUint16(28, nameBytes.length, true);
  centralView.setUint16(36, old ? old.getUint16(36, true) : 0, true);
  centralView.setUint32(38, old ? old.getUint32(38, true) : 0, true);
  central.set(nameBytes, 46);
  return { local, central };
}

/**
 * Writes the archive again. An entry that `changes` does not name keeps its
 * local record and its directory record byte for byte (only the stored offset
 * moves). A changed entry keeps its place in the order; a new one goes last.
 */
export function writeZip(archive: ZipArchive, changes: ReadonlyMap<string, Uint8Array>): Uint8Array {
  const written: WrittenEntry[] = archive.entries.map((entry) => {
    const content = changes.get(entry.name);
    return content ? freshEntry(entry.name, content, entry) : { local: entry.localRecord, central: entry.centralRecord };
  });
  for (const [name, content] of changes) {
    if (!archive.entries.some((entry) => entry.name === name)) written.push(freshEntry(name, content, undefined));
  }
  if (written.length >= 0xffff) throw new DocxFormatError('The zip has too many entries.');

  const localSize = written.reduce((sum, entry) => sum + entry.local.length, 0);
  const centralSize = written.reduce((sum, entry) => sum + entry.central.length, 0);
  if (localSize + centralSize >= 0xffffffff) throw new DocxFormatError('The zip is too large.');
  const out = new Uint8Array(localSize + centralSize + 22 + archive.comment.length);
  const outView = view(out);

  let at = 0;
  const offsets: number[] = [];
  for (const entry of written) {
    offsets.push(at);
    out.set(entry.local, at);
    at += entry.local.length;
  }
  written.forEach((entry, index) => {
    out.set(entry.central, at);
    outView.setUint32(at + 42, offsets[index], true);
    at += entry.central.length;
  });

  outView.setUint32(at, END_SIGNATURE, true);
  outView.setUint16(at + 8, written.length, true);
  outView.setUint16(at + 10, written.length, true);
  outView.setUint32(at + 12, centralSize, true);
  outView.setUint32(at + 16, localSize, true);
  outView.setUint16(at + 20, archive.comment.length, true);
  out.set(archive.comment, at + 22);
  return out;
}

let crcTable: Uint32Array | undefined;

export function crc32(data: Uint8Array): number {
  if (!crcTable) {
    crcTable = new Uint32Array(256);
    for (let n = 0; n < 256; n++) {
      let c = n;
      for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
      crcTable[n] = c >>> 0;
    }
  }
  let crc = 0xffffffff;
  for (let i = 0; i < data.length; i++) crc = crcTable[(crc ^ data[i]) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}
