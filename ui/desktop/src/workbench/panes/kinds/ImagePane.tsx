import { LoaderCircle } from 'lucide-react';
import { cn } from '../../../utils';
import { deskClass } from '../paneStyles';
import { useLoadedValue } from '../useLoadedValue';

export interface ImagePaneProps {
  /** The name of the image: its text for assistive technology. */
  title: string;
  /** Gives a URL of the image (a file URL or a data URL). Keep its identity stable (`useCallback`). */
  loadSrc: () => Promise<string>;
  /** Change it when the file changes on disk. */
  revisionKey?: string | number;
}

/** An image of the matter (a figure, a crop, a scan), fitted to the pane. */
export function ImagePane({ title, loadSrc, revisionKey }: ImagePaneProps) {
  const loaded = useLoadedValue(loadSrc, revisionKey);

  return (
    <div
      className={cn('flex h-full min-h-0 items-center justify-center overflow-auto p-5', deskClass)}
    >
      {loaded.status === 'loading' ? (
        <div className="flex items-center gap-2 text-xs text-text-secondary">
          <LoaderCircle className="size-3.5 animate-spin" />
          Opening…
        </div>
      ) : loaded.status === 'failed' ? (
        <div className="flex flex-col items-center gap-1 px-6 text-center">
          <p className="text-sm font-medium text-text-primary">This image cannot show here</p>
          <p className="max-w-xs text-xs leading-relaxed text-text-secondary">
            It was moved, or it is not an image that the app can read.
          </p>
        </div>
      ) : (
        <img
          src={loaded.value}
          alt={title}
          draggable={false}
          className="max-h-full max-w-full rounded-[2px] bg-white object-contain shadow-[0_0_0_0.5px_rgb(0_0_0/0.14),0_1px_2px_rgb(0_0_0/0.05)]"
        />
      )}
    </div>
  );
}
