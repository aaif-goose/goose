import { useCallback, useState, useRef, useEffect } from 'react';
import { compressImageDataUrl, errorMessage } from '../utils/conversionUtils';
import { defineMessages, useIntl } from '../i18n';
import { toastError } from '../toasts';

const i18n = defineMessages({
  attachmentLimit: {
    id: 'fileDrop.attachmentLimit',
    defaultMessage: 'Attach one document up to 30 MiB per message',
  },
});

export const MAX_DOCUMENT_BYTES = 30 * 1024 * 1024;

export function externalBackend() {
  return window.appConfig?.get('GOOSE_EXTERNAL_BACKEND') === true;
}

export interface DroppedFile {
  id: string;
  path: string;
  name: string;
  type: string;
  isImage: boolean;
  dataUrl?: string;
  blob?: string;
  isLoading?: boolean;
  error?: string;
}

export const useFileDrop = () => {
  const intl = useIntl();
  const [droppedFiles, setDroppedFiles] = useState<DroppedFile[]>([]);
  const activeReadersRef = useRef<Set<FileReader>>(new Set());

  // Cleanup effect to prevent memory leaks
  useEffect(() => {
    return () => {
      // Abort any active FileReaders on unmount
      // eslint-disable-next-line react-hooks/exhaustive-deps
      const readers = activeReadersRef.current;
      readers.forEach((reader) => {
        try {
          reader.abort();
        } catch {
          // Reader might already be done, ignore errors
        }
      });
      readers.clear();
    };
  }, []);

  const rejectUnsupportedFiles = useCallback(
    (files: File[], existing = droppedFiles): File[] => {
      if (!externalBackend()) return files;
      let taken = existing.some((file) => !file.isImage && !file.error);
      const rejected: string[] = [];
      const accepted = files.filter((file) => {
        if (file.type.startsWith('image/')) return true;
        if (taken || file.size > MAX_DOCUMENT_BYTES) {
          rejected.push(file.name);
          return false;
        }
        taken = true;
        return true;
      });
      if (rejected.length) {
        toastError({ title: intl.formatMessage(i18n.attachmentLimit), msg: rejected.join(', ') });
      }
      return accepted;
    },
    [intl, droppedFiles]
  );

  const addDroppedFiles = useCallback(async (files: File[]) => {
    if (files.length > 0) {
      const droppedFileObjects: DroppedFile[] = [];

      for (let i = 0; i < files.length; i++) {
        const file = files[i];

        let droppedFile: DroppedFile;

        try {
          const path = externalBackend() ? '' : window.electron.getPathForFile(file);
          const isImage = file.type.startsWith('image/');

          droppedFile = {
            id: `dropped-${Date.now()}-${i}`,
            path,
            name: file.name,
            type: file.type,
            isImage,
            isLoading: isImage || externalBackend(),
          };
        } catch (error) {
          console.error('Error processing file:', file.name, error);
          // Create an error file object
          droppedFile = {
            id: `dropped-error-${Date.now()}-${i}`,
            path: '',
            name: file.name,
            type: file.type,
            isImage: false,
            isLoading: false,
            error: `Failed to get file path: ${errorMessage(error, 'Unknown error')}`,
          };
        }

        droppedFileObjects.push(droppedFile);

        if (droppedFile.isLoading && !droppedFile.error) {
          const reader = new FileReader();
          activeReadersRef.current.add(reader);

          reader.onload = async (event) => {
            const dataUrl = event.target?.result as string;
            try {
              const content = droppedFile.isImage
                ? { dataUrl: await compressImageDataUrl(dataUrl) }
                : { blob: dataUrl.slice(dataUrl.indexOf(',') + 1) };
              setDroppedFiles((prev) =>
                prev.map((f) =>
                  f.id === droppedFile.id ? { ...f, ...content, isLoading: false } : f
                )
              );
            } catch (compressionError) {
              console.error('Failed to compress image:', file.name, compressionError);
              setDroppedFiles((prev) =>
                prev.map((f) =>
                  f.id === droppedFile.id
                    ? { ...f, error: 'Failed to compress image', isLoading: false }
                    : f
                )
              );
            }
            activeReadersRef.current.delete(reader);
          };

          reader.onerror = () => {
            console.error('Failed to read file:', file.name);
            setDroppedFiles((prev) =>
              prev.map((f) =>
                f.id === droppedFile.id
                  ? { ...f, error: 'Failed to read file', isLoading: false }
                  : f
              )
            );
            activeReadersRef.current.delete(reader);
          };

          reader.onabort = () => {
            activeReadersRef.current.delete(reader);
          };

          reader.readAsDataURL(file);
        }
      }

      setDroppedFiles((prev) => [...prev, ...droppedFileObjects]);
    }
  }, []);

  const handleDrop = useCallback(
    (e: React.DragEvent<HTMLDivElement>) => {
      e.preventDefault();
      return addDroppedFiles(rejectUnsupportedFiles(Array.from(e.dataTransfer.files)));
    },
    [addDroppedFiles, rejectUnsupportedFiles]
  );

  const handleDragOver = useCallback((e: React.DragEvent<HTMLDivElement>) => {
    e.preventDefault();
  }, []);

  return {
    droppedFiles,
    setDroppedFiles,
    handleDrop,
    handleDragOver,
    rejectUnsupportedFiles,
    addDroppedFiles,
  };
};
