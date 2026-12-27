import { useState } from 'react';
import { Brain } from 'lucide-react';
import MarkdownContent from './MarkdownContent';
import {
  WorkLogChevron,
  WorkLogDetails,
  WorkLogRow,
  WorkLogTimestamp,
} from './toolcalls/WorkLog';
import { formatThoughtPreview } from './toolcalls/toolCallPresentation';
import { useWorkLogSettings } from './toolcalls/useWorkLogSettings';

interface ThinkingContentProps {
  content: string;
  timestamp?: string;
  isStreaming?: boolean;
  showPreview?: boolean;
  onExpandChange?: (expanded: boolean) => void;
}

export default function ThinkingContent({
  content,
  timestamp,
  isStreaming = false,
  showPreview = false,
  onExpandChange,
}: ThinkingContentProps) {
  const { showThinking } = useWorkLogSettings();
  const [manualToggle, setManualToggle] = useState<boolean | null>(null);

  // Wait for the setting so 'never' and 'always' do not flash a collapsed block.
  if (showThinking === null || showThinking === 'never') {
    return null;
  }

  const expanded = manualToggle !== null ? manualToggle : showThinking === 'always';
  const preview = showPreview && !expanded ? formatThoughtPreview(content) : null;

  const toggle = () => {
    const next = !expanded;
    setManualToggle(next);
    onExpandChange?.(next);
  };

  return (
    <WorkLogRow
      icon={<Brain className="size-3.5 shrink-0 text-text-tertiary" aria-hidden="true" />}
      label={
        preview && preview !== 'Thinking' ? (
          <span className="truncate text-text-secondary">{preview}</span>
        ) : (
          <span className="italic text-text-secondary">Thinking</span>
        )
      }
      shimmer={isStreaming && !expanded}
      interactive
      expanded={expanded}
      ariaLabel="Thinking"
      onToggle={toggle}
      trailing={
        <>
          <WorkLogTimestamp timestamp={timestamp} />
          <WorkLogChevron expanded={expanded} />
        </>
      }
    >
      {expanded && (
        <WorkLogDetails followLive={isStreaming} className="text-xs italic text-text-secondary">
          <MarkdownContent content={content} />
        </WorkLogDetails>
      )}
    </WorkLogRow>
  );
}
