import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { defineMessages, useIntl } from '../i18n';
import { cn } from '../utils';
import { Dialog, DialogContent, DialogTitle } from './ui/dialog';

const i18n = defineMessages({
  unableToLoad: {
    id: 'imagePreview.unableToLoad',
    defaultMessage: 'Unable to load image',
  },
  altText: {
    id: 'imagePreview.altText',
    defaultMessage: 'PatBeam image',
  },
  clickToExpand: {
    id: 'imagePreview.clickToExpand',
    defaultMessage: 'Click to expand',
  },
  viewerTitle: {
    id: 'imagePreview.viewerTitle',
    defaultMessage: 'Image viewer',
  },
});

interface ImagePreviewProps {
  src: string;
}

const MAX_SCALE = 4;
// Mirrors max-w/h-[calc(100%-10rem)] on the scroll box so a fitted image always stays inside it.
const FIT_GUTTER = 164;

const clamp = (value: number, min: number, max: number) => Math.min(Math.max(value, min), max);

const fitScale = (size: { width: number; height: number }) =>
  Math.min(
    (window.innerWidth - FIT_GUTTER) / size.width,
    (window.innerHeight - FIT_GUTTER) / size.height
  );

export default function ImagePreview({ src }: ImagePreviewProps) {
  const intl = useIntl();
  const [isViewerOpen, setIsViewerOpen] = useState(false);
  const [error, setError] = useState(false);
  const [scale, setScale] = useState(1);
  const [naturalSize, setNaturalSize] = useState<{ width: number; height: number } | null>(null);
  const [pannable, setPannable] = useState(false);
  // eslint-disable-next-line no-undef -- HTMLImageElement is not in eslint.config.js's manual globals list
  const thumbnailRef = useRef<HTMLImageElement>(null);
  const scrollBoxRef = useRef<HTMLDivElement>(null);
  const zoomAnchorRef = useRef<{
    clientX: number;
    clientY: number;
    rectLeft: number;
    rectTop: number;
    scrollLeft: number;
    scrollTop: number;
    from: number;
  } | null>(null);
  const dragRef = useRef<{
    clientX: number;
    clientY: number;
    scrollLeft: number;
    scrollTop: number;
  } | null>(null);

  const handleOpenChange = (open: boolean) => {
    setIsViewerOpen(open);
    if (!open) {
      dragRef.current = null;
      zoomAnchorRef.current = null;
    }
  };

  // Reset on open rather than on close: the dialog stays mounted for its exit animation, so
  // resetting there would snap the image back to 100% while it fades out.
  const openViewer = () => {
    setScale(1);
    setIsViewerOpen(true);
  };

  const toggleFit = () => {
    if (!naturalSize) return;
    const fit = Math.min(fitScale(naturalSize), MAX_SCALE);
    // A fit that is effectively 100% still has to move a zoomed-in image back to 100%.
    const target = Math.abs(fit - 1) < 0.01 ? 1 : fit;
    setScale((previous) => (Math.abs(previous - target) < 0.01 ? 1 : target));
  };

  useEffect(() => {
    const box = scrollBoxRef.current;
    if (!isViewerOpen || !box || !naturalSize) return;
    const handleWheel = (event: WheelEvent) => {
      if (!event.ctrlKey && !event.metaKey) return;
      event.preventDefault();
      const deltaPx =
        event.deltaMode === 1
          ? event.deltaY * 16
          : event.deltaMode === 2
            ? event.deltaY * box.clientHeight
            : event.deltaY;
      const factor = Math.exp(-deltaPx * 0.002);
      const min = Math.min(1, fitScale(naturalSize));
      // A wheel event that lands on a zoom limit leaves the image still, so it must not park an
      // anchor that a later zoom would consume.
      if (clamp(scale * factor, min, MAX_SCALE) === scale) return;
      const rect = box.getBoundingClientRect();
      zoomAnchorRef.current = {
        clientX: event.clientX,
        clientY: event.clientY,
        rectLeft: rect.left,
        rectTop: rect.top,
        scrollLeft: box.scrollLeft,
        scrollTop: box.scrollTop,
        from: scale,
      };
      setScale((previous) => clamp(previous * factor, min, MAX_SCALE));
    };
    box.addEventListener('wheel', handleWheel, { passive: false });
    return () => box.removeEventListener('wheel', handleWheel);
  }, [isViewerOpen, naturalSize, scale]);

  useLayoutEffect(() => {
    if (!isViewerOpen || !naturalSize) return;
    const box = scrollBoxRef.current;
    if (!box) return;
    const anchor = zoomAnchorRef.current;
    if (anchor) {
      zoomAnchorRef.current = null;
      const ratio = scale / anchor.from;
      const rect = box.getBoundingClientRect();
      box.scrollLeft =
        (anchor.scrollLeft + (anchor.clientX - anchor.rectLeft)) * ratio -
        (anchor.clientX - rect.left);
      box.scrollTop =
        (anchor.scrollTop + (anchor.clientY - anchor.rectTop)) * ratio -
        (anchor.clientY - rect.top);
    }
    setPannable(box.scrollWidth > box.clientWidth + 1 || box.scrollHeight > box.clientHeight + 1);
  }, [scale, naturalSize, isViewerOpen]);

  if (error) {
    return (
      <div className="text-red-500 text-xs italic mt-1 mb-1">
        {intl.formatMessage(i18n.unableToLoad)}
      </div>
    );
  }

  const altText = intl.formatMessage(i18n.altText);

  return (
    <div className={`image-preview mt-2 mb-2`}>
      <img
        ref={thumbnailRef}
        src={src}
        alt={altText}
        onError={() => setError(true)}
        onClick={openViewer}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            openViewer();
          }
        }}
        tabIndex={0}
        role="button"
        aria-haspopup="dialog"
        className="rounded border border-border-primary cursor-pointer hover:border-border-primary transition-all max-h-40 max-w-40 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2"
        style={{ objectFit: 'contain' }}
      />
      <div className="text-xs text-text-secondary mt-1">
        {intl.formatMessage(i18n.clickToExpand)}
      </div>
      <Dialog open={isViewerOpen} onOpenChange={handleOpenChange}>
        <DialogContent
          aria-describedby={undefined}
          onCloseAutoFocus={(e) => {
            e.preventDefault();
            thumbnailRef.current?.focus();
          }}
          onClick={(event) => {
            if (event.target === event.currentTarget) {
              handleOpenChange(false);
            }
          }}
          className="top-0 left-0 flex h-full w-full max-w-none no-drag translate-x-0 translate-y-0 items-center justify-center gap-0 border-none bg-transparent p-0 shadow-none sm:max-w-none data-[state=open]:[--tw-enter-scale:1]! data-[state=closed]:[--tw-exit-scale:1]!"
          closeClassName="no-drag bg-black/60 p-1.5 text-white opacity-100 hover:bg-black/80 hover:text-white"
        >
          <DialogTitle className="sr-only">{intl.formatMessage(i18n.viewerTitle)}</DialogTitle>
          <div
            ref={scrollBoxRef}
            className={cn(
              'max-h-[calc(100vh-10rem)] max-w-[calc(100vw-10rem)] overflow-auto select-none outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-border-active',
              pannable && 'cursor-grab active:cursor-grabbing'
            )}
            tabIndex={0}
            onDoubleClick={toggleFit}
            onPointerDown={(event) => {
              if (event.button !== 0) return;
              dragRef.current = {
                clientX: event.clientX,
                clientY: event.clientY,
                scrollLeft: event.currentTarget.scrollLeft,
                scrollTop: event.currentTarget.scrollTop,
              };
              event.currentTarget.setPointerCapture(event.pointerId);
            }}
            onPointerMove={(event) => {
              const drag = dragRef.current;
              if (!drag) return;
              event.currentTarget.scrollLeft = drag.scrollLeft - (event.clientX - drag.clientX);
              event.currentTarget.scrollTop = drag.scrollTop - (event.clientY - drag.clientY);
            }}
            onPointerUp={(event) => {
              if (event.currentTarget.hasPointerCapture(event.pointerId)) {
                event.currentTarget.releasePointerCapture(event.pointerId);
              }
              dragRef.current = null;
            }}
            onLostPointerCapture={() => {
              dragRef.current = null;
            }}
          >
            <img
              src={src}
              alt={altText}
              draggable={false}
              onLoad={(event) => {
                const { naturalWidth, naturalHeight } = event.currentTarget;
                if (naturalWidth > 0 && naturalHeight > 0) {
                  setNaturalSize({ width: naturalWidth, height: naturalHeight });
                }
              }}
              className="mx-auto block max-h-none max-w-none"
              style={naturalSize ? { width: naturalSize.width * scale } : undefined}
            />
          </div>
        </DialogContent>
      </Dialog>
    </div>
  );
}
