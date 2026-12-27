export type ToolCallArgumentValue =
  | string
  | number
  | boolean
  | null
  | ToolCallArgumentValue[]
  | { [key: string]: ToolCallArgumentValue };

interface ToolCallArgumentsProps {
  args: Record<string, ToolCallArgumentValue>;
}

function formatValue(value: ToolCallArgumentValue): string {
  if (typeof value === 'string') return value;
  if (typeof value === 'object' && value !== null) return JSON.stringify(value, null, 2);
  return String(value);
}

export function ToolCallArguments({ args }: ToolCallArgumentsProps) {
  const entries = Object.entries(args).filter(([, value]) => value !== undefined);
  if (entries.length === 0) return null;

  return (
    <div className="flex flex-col gap-1 font-mono text-xs leading-relaxed">
      {entries.map(([key, value]) => {
        const text = formatValue(value).trim();
        const isMultiline = text.includes('\n');
        return (
          <div
            key={key}
            className={
              isMultiline ? 'flex flex-col gap-0.5' : 'flex min-w-0 items-baseline gap-2'
            }
          >
            <span className="shrink-0 text-text-tertiary">{key}</span>
            {isMultiline ? (
              <pre className="whitespace-pre-wrap break-words text-text-secondary">{text}</pre>
            ) : (
              <span className="min-w-0 break-all text-text-primary/85">{text}</span>
            )}
          </div>
        );
      })}
    </div>
  );
}
