import { useAiProvider } from '../../components/onboarding/AiProviderContext';
import { Button } from '../../components/ui/button';

export function NeedsProviderCard({ title, description }: { title: string; description: string }) {
  const { connect } = useAiProvider();
  return (
    <div className="rounded-xl border border-border-primary px-4 py-4">
      <p className="text-[13px] font-medium text-text-primary">{title}</p>
      <p className="mb-3 mt-0.5 text-xs leading-relaxed text-text-tertiary">{description}</p>
      <Button size="sm" onClick={connect}>
        Connect a provider
      </Button>
    </div>
  );
}
