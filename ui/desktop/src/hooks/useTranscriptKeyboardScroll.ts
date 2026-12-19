import { type RefObject, useEffect } from 'react';
import type { ScrollAreaHandle } from '../components/ui/scroll-area';

const PAGE_SCROLL_KEYS = new Set(['PageUp', 'PageDown', 'Home', 'End']);

function isEditableElement(element: Element | null): boolean {
  if (!element) return false;
  if (
    element instanceof HTMLInputElement ||
    element instanceof HTMLTextAreaElement ||
    element instanceof HTMLSelectElement
  ) {
    return true;
  }
  return element instanceof HTMLElement && element.isContentEditable;
}

function isBlockedOverlayTarget(element: Element | null): boolean {
  if (!(element instanceof HTMLElement)) return false;
  return (
    element.closest(
      '[role="dialog"], [role="alertdialog"], [role="menu"], [role="listbox"], [data-radix-menu-content], [data-radix-select-content]'
    ) !== null
  );
}

function isChatComposer(
  element: Element | null,
  composerRef: RefObject<HTMLTextAreaElement | null>
): element is HTMLTextAreaElement {
  return !!composerRef.current && element === composerRef.current;
}

/**
 * PageUp/PageDown (and Home/End in safe cases) scroll the chat transcript even
 * while the message composer keeps focus.
 */
export function useTranscriptKeyboardScroll(
  scrollRef: RefObject<ScrollAreaHandle | null>,
  composerRef: RefObject<HTMLTextAreaElement | null>,
  enabled: boolean
) {
  useEffect(() => {
    if (!enabled) return;

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      if (!PAGE_SCROLL_KEYS.has(event.key)) return;
      if (event.isComposing) return;

      const active = document.activeElement;
      if (isBlockedOverlayTarget(active)) return;

      // Find-in-chat and other non-composer fields keep native key behavior.
      if (isEditableElement(active) && !isChatComposer(active, composerRef)) {
        return;
      }

      const scroll = scrollRef.current;
      if (!scroll?.viewportRef.current) return;

      // Multi-line editing: keep Home/End for caret movement inside the composer.
      if (
        (event.key === 'Home' || event.key === 'End') &&
        isChatComposer(active, composerRef) &&
        active.value.includes('\n')
      ) {
        return;
      }

      event.preventDefault();

      switch (event.key) {
        case 'PageUp':
          scroll.scrollByPage(-1);
          break;
        case 'PageDown':
          scroll.scrollByPage(1);
          break;
        case 'Home':
          scroll.scrollToPosition({ top: 0, behavior: 'auto' });
          break;
        case 'End':
          scroll.scrollToBottom();
          break;
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [scrollRef, composerRef, enabled]);
}
