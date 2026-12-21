import { useCallback, useEffect, useRef, useState } from 'react';
import type { MatterAnnotation, MatterElectronAPI } from '../../matter/types';
import {
  type AnnotationAnchor,
  type AnnotationRecord,
  annotationsReducer,
  parseAnnotationRecord,
} from '../annotations';

export const DEFAULT_ANNOTATION_AUTHOR = 'You';

export interface CreateMatterAnnotationInput {
  document: string;
  anchor: AnnotationAnchor;
  body?: string;
  jobId?: string;
  author?: string;
}

export interface UseMatterAnnotationsOptions {
  folderPath: string | null;
  openPdfPaths: readonly string[];
  fileRevisions: Readonly<Record<string, number>>;
}

export interface MatterAnnotationsState {
  annotations: readonly AnnotationRecord[];
  sha256ByPath: Readonly<Record<string, string>>;
  ensureFileSha256: (relativePath: string) => Promise<string | undefined>;
  createAnnotation: (input: CreateMatterAnnotationInput) => Promise<AnnotationRecord | null>;
  replyAnnotation: (id: string, body: string, author?: string) => Promise<AnnotationRecord | null>;
  resolveAnnotation: (id: string, resolvedBy?: string) => Promise<AnnotationRecord | null>;
  reopenAnnotation: (id: string) => Promise<AnnotationRecord | null>;
}

function getMatterApi(): MatterElectronAPI | null {
  return window.electron?.matter ?? null;
}

function parseAnnotations(raw: readonly MatterAnnotation[]): AnnotationRecord[] {
  const parsed: AnnotationRecord[] = [];
  for (const item of raw) {
    const record = parseAnnotationRecord(item);
    if (record) {
      parsed.push(record);
    }
  }
  return parsed;
}

/**
 * Manages persisted PDF annotations and per-file SHA-256 hashes for the active matter.
 * Loads annotations via IPC, subscribes to external `.patbeam/annotations/` watcher updates,
 * and lazily hashes open PDFs (recomputing when a file's revision changes).
 */
export function useMatterAnnotations({
  folderPath,
  openPdfPaths,
  fileRevisions,
}: UseMatterAnnotationsOptions): MatterAnnotationsState {
  const [annotations, setAnnotations] = useState<readonly AnnotationRecord[]>([]);
  const [sha256ByPath, setSha256ByPath] = useState<Record<string, string>>({});

  const folderPathRef = useRef<string | null>(folderPath);
  folderPathRef.current = folderPath;
  const fileRevisionsRef = useRef(fileRevisions);
  fileRevisionsRef.current = fileRevisions;
  const sha256ByPathRef = useRef(sha256ByPath);
  sha256ByPathRef.current = sha256ByPath;

  const computedRevByPathRef = useRef<Map<string, number | undefined>>(new Map());
  const inFlightHashRef = useRef<Map<string, Promise<string | undefined>>>(new Map());

  // Load annotations for the active matter whenever the folder changes
  useEffect(() => {
    setAnnotations([]);
    setSha256ByPath({});
    computedRevByPathRef.current.clear();
    inFlightHashRef.current.clear();

    const api = getMatterApi();
    if (!folderPath || !api || typeof api.listAnnotations !== 'function') {
      return undefined;
    }

    let active = true;
    void api
      .listAnnotations(folderPath)
      .then((loaded) => {
        if (!active || folderPathRef.current !== folderPath) {
          return;
        }
        const parsed = parseAnnotations(loaded);
        setAnnotations((prev) => annotationsReducer(prev, { type: 'load', annotations: parsed }));
      })
      .catch((error) => {
        console.error('Failed to load matter annotations:', error);
      });

    return () => {
      active = false;
    };
  }, [folderPath]);

  // Subscribe to watcher notifications from `.patbeam/annotations/`
  useEffect(() => {
    const api = getMatterApi();
    if (!api || typeof api.onMatterAnnotationsChanged !== 'function') {
      return undefined;
    }

    return api.onMatterAnnotationsChanged((event) => {
      if (!folderPathRef.current || event.folderPath !== folderPathRef.current) {
        return;
      }
      const parsed = parseAnnotations(event.annotations);
      setAnnotations((prev) => annotationsReducer(prev, { type: 'load', annotations: parsed }));
    });
  }, []);

  const ensureFileSha256 = useCallback(async (relativePath: string): Promise<string | undefined> => {
    const currentFolder = folderPathRef.current;
    const api = getMatterApi();
    if (!currentFolder || !relativePath || !api || typeof api.getFileSha256 !== 'function') {
      return undefined;
    }

    const rev = fileRevisionsRef.current[relativePath];
    const cached = sha256ByPathRef.current[relativePath];
    if (
      cached &&
      computedRevByPathRef.current.has(relativePath) &&
      computedRevByPathRef.current.get(relativePath) === rev
    ) {
      return cached;
    }

    const requestKey = `${currentFolder}::${relativePath}::${rev ?? ''}`;
    const existingPromise = inFlightHashRef.current.get(requestKey);
    if (existingPromise) {
      return existingPromise;
    }

    const promise = api
      .getFileSha256(currentFolder, relativePath)
      .then((digest) => {
        if (
          folderPathRef.current === currentFolder &&
          fileRevisionsRef.current[relativePath] === rev
        ) {
          computedRevByPathRef.current.set(relativePath, rev);
          setSha256ByPath((prev) =>
            prev[relativePath] === digest ? prev : { ...prev, [relativePath]: digest }
          );
        }
        return digest;
      })
      .catch((error) => {
        console.error(`Failed to compute SHA-256 for ${relativePath}:`, error);
        return undefined;
      })
      .finally(() => {
        inFlightHashRef.current.delete(requestKey);
      });

    inFlightHashRef.current.set(requestKey, promise);
    return promise;
  }, []);

  // Lazily hash every currently open PDF and re-hash if its revision changes
  const openPdfKey = openPdfPaths.join('\0');
  useEffect(() => {
    if (!folderPath || !openPdfKey) {
      return;
    }
    const uniquePaths = new Set(openPdfKey.split('\0').filter(Boolean));
    for (const relativePath of uniquePaths) {
      const rev = fileRevisions[relativePath];
      const hasFreshHash =
        Boolean(sha256ByPathRef.current[relativePath]) &&
        computedRevByPathRef.current.has(relativePath) &&
        computedRevByPathRef.current.get(relativePath) === rev;
      if (!hasFreshHash) {
        void ensureFileSha256(relativePath);
      }
    }
  }, [folderPath, openPdfKey, fileRevisions, ensureFileSha256]);

  const mergeRecord = useCallback((raw: MatterAnnotation): AnnotationRecord | null => {
    const parsed = parseAnnotationRecord(raw);
    if (!parsed) {
      return null;
    }
    setAnnotations((prev) => annotationsReducer(prev, { type: 'load', annotations: [parsed] }));
    return parsed;
  }, []);

  const createAnnotation = useCallback(
    async (input: CreateMatterAnnotationInput): Promise<AnnotationRecord | null> => {
      const currentFolder = folderPathRef.current;
      const api = getMatterApi();
      if (!currentFolder || !api || typeof api.createAnnotation !== 'function') {
        return null;
      }

      const documentPath = input.document.replace(/\\/g, '/');
      const sha256 =
        input.anchor.sha256 ??
        sha256ByPathRef.current[documentPath] ??
        (await ensureFileSha256(documentPath));
      const trimmedBody = input.body?.trim();

      try {
        const created = await api.createAnnotation(currentFolder, {
          document: documentPath,
          ...(sha256 ? { sha256 } : {}),
          anchor: {
            ...input.anchor,
            document: documentPath,
            ...(sha256 ? { sha256 } : {}),
          },
          ...(trimmedBody
            ? {
                initialReply: {
                  author: input.author?.trim() || DEFAULT_ANNOTATION_AUTHOR,
                  role: 'attorney',
                  body: trimmedBody,
                },
              }
            : {}),
          ...(input.jobId ? { jobId: input.jobId } : {}),
        });
        if (folderPathRef.current !== currentFolder) {
          return null;
        }
        return mergeRecord(created);
      } catch (error) {
        console.error('Failed to create annotation:', error);
        return null;
      }
    },
    [ensureFileSha256, mergeRecord]
  );

  const replyAnnotation = useCallback(
    async (id: string, body: string, author?: string): Promise<AnnotationRecord | null> => {
      const currentFolder = folderPathRef.current;
      const api = getMatterApi();
      const trimmedBody = body.trim();
      if (!currentFolder || !api || typeof api.replyAnnotation !== 'function' || !trimmedBody) {
        return null;
      }

      try {
        const updated = await api.replyAnnotation(currentFolder, id, {
          author: author?.trim() || DEFAULT_ANNOTATION_AUTHOR,
          role: 'attorney',
          body: trimmedBody,
        });
        if (folderPathRef.current !== currentFolder) {
          return null;
        }
        return mergeRecord(updated);
      } catch (error) {
        console.error('Failed to reply to annotation:', error);
        return null;
      }
    },
    [mergeRecord]
  );

  const resolveAnnotation = useCallback(
    async (id: string, resolvedBy?: string): Promise<AnnotationRecord | null> => {
      const currentFolder = folderPathRef.current;
      const api = getMatterApi();
      if (!currentFolder || !api || typeof api.resolveAnnotation !== 'function') {
        return null;
      }

      try {
        const updated = await api.resolveAnnotation(
          currentFolder,
          id,
          resolvedBy?.trim() || DEFAULT_ANNOTATION_AUTHOR
        );
        if (folderPathRef.current !== currentFolder) {
          return null;
        }
        return mergeRecord(updated);
      } catch (error) {
        console.error('Failed to resolve annotation:', error);
        return null;
      }
    },
    [mergeRecord]
  );

  const reopenAnnotation = useCallback(
    async (id: string): Promise<AnnotationRecord | null> => {
      const currentFolder = folderPathRef.current;
      const api = getMatterApi();
      if (!currentFolder || !api || typeof api.reopenAnnotation !== 'function') {
        return null;
      }

      try {
        const updated = await api.reopenAnnotation(currentFolder, id);
        if (folderPathRef.current !== currentFolder) {
          return null;
        }
        return mergeRecord(updated);
      } catch (error) {
        console.error('Failed to reopen annotation:', error);
        return null;
      }
    },
    [mergeRecord]
  );

  return {
    annotations,
    sha256ByPath,
    ensureFileSha256,
    createAnnotation,
    replyAnnotation,
    resolveAnnotation,
    reopenAnnotation,
  };
}
