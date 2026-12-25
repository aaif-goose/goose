import { useId, useMemo, useState } from 'react';
import {
  type OfferedPackage,
  type PackageOffer,
  type ResponseChoice,
  type ResponseChoiceOption,
  type ResponseStrength,
  selectionHeading,
  selectionMessage,
} from '@patbeam/craft';
import { Button } from '../../components/ui/button';
import { cn } from '../../utils';
import { PATBEAM_VIEW_OPEN_LINK_EVENT } from '../views/patbeamLinkRouter';
import { offerFromToolCall } from './offerFromToolCall';
import { useResponseChat } from './responseChatContext';

const focusClass =
  'focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring-primary';

/** The words stay in the text colour: the status colours are too light for small text. */
const STRENGTH: Record<ResponseStrength, { label: string; dot: string }> = {
  strong: { label: 'Strong', dot: 'bg-background-success' },
  fair: { label: 'Fair', dot: 'bg-background-warning' },
  weak: { label: 'Weak', dot: 'bg-background-danger' },
};

interface OfferWords {
  region: string;
  title: string;
  point: string;
  pack: string;
  protection: string;
  answers: string;
  drafts: string;
  noBasis: string;
  button: string;
  placeholder: string;
}

const WORDS: Record<PackageOffer['kind'], OfferWords> = {
  response: {
    region: 'Response packages',
    title: 'Choose a response package',
    point: 'Objection',
    pack: 'package',
    protection: 'Protection that remains',
    answers: 'Answer to each objection',
    drafts: 'PatBeam then drafts',
    noBasis: 'No basis found yet. Check it before you use this wording.',
    button: 'Draft package',
    placeholder: 'Your own claim wording, points not to argue, or parts of another package',
  },
  filing: {
    region: 'Filing plans',
    title: 'Choose a filing plan',
    point: 'Question',
    pack: 'plan',
    protection: 'Protection you can get',
    answers: 'How it deals with each question',
    drafts: 'PatBeam then prepares',
    noBasis: 'Not found in the disclosure yet. Ask the inventors before you use this wording.',
    button: 'Prepare plan',
    placeholder: 'Your own claim wording, countries, budget, or parts of another plan',
  },
  grant: {
    region: 'Grant packages',
    title: 'Choose what to do before the grant',
    point: 'Point',
    pack: 'package',
    protection: 'Protection you get',
    answers: 'How it deals with each point',
    drafts: 'PatBeam then prepares',
    noBasis: 'No basis found yet. Check it before you use this wording.',
    button: 'Prepare package',
    placeholder: 'Your own corrections, claim wording, or parts of another package',
  },
  defence: {
    region: 'Defence packages',
    title: 'Choose how to defend the patent',
    point: 'Attack',
    pack: 'package',
    protection: 'Protection that remains',
    answers: 'Answer to each attack',
    drafts: 'PatBeam then drafts',
    noBasis: 'No basis found yet. Check it before you use this wording.',
    button: 'Prepare package',
    placeholder: 'Your own fallback wording, points not to argue, or parts of another package',
  },
};

function DateNote({ offer }: { offer: PackageOffer }) {
  if (!offer.dateNote) return null;
  return offer.kind === 'filing' ? (
    <p className="mt-0.5 text-xs leading-[17px] text-text-primary">
      {offer.dateNote} Confirm it with the inventors.
    </p>
  ) : (
    <p className="mt-0.5 text-xs leading-[17px] text-text-secondary">
      Response period: {offer.dateNote}. Computed by PatBeam. Confirm it in your docketing system.
    </p>
  );
}

function Strength({ value }: { value: ResponseStrength }) {
  return (
    <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
      <span
        className={cn('size-2 flex-none rounded-full', STRENGTH[value].dot)}
        aria-hidden="true"
      />
      {STRENGTH[value].label}
    </span>
  );
}

function Comparison({ offer, selectedId }: { offer: PackageOffer; selectedId: string }) {
  return (
    <div className="overflow-x-auto">
      <table className="w-full border-collapse text-xs leading-[17px]">
        <thead>
          <tr className="text-left text-text-secondary">
            <th scope="col" className="py-1.5 pr-3 font-medium">
              {WORDS[offer.kind].point}
            </th>
            {offer.packages.map(({ id }) => (
              <th
                key={id}
                scope="col"
                className={cn('px-2 py-1.5 font-medium', id === selectedId && 'text-text-primary')}
              >
                {id}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {offer.points.map((point) => (
            <tr key={point.id} className="border-t border-border-secondary align-top">
              <th scope="row" className="py-2 pr-3 text-left text-text-primary [font-weight:400]">
                {point.title}
                <span className="mt-0.5 block text-text-secondary">{point.finding}</span>
              </th>
              {offer.packages.map((pack) => {
                const answer = pack.answers.find((item) => item.point === point.id);
                return (
                  <td
                    key={pack.id}
                    className={cn(
                      'px-2 py-2 text-text-primary',
                      pack.id === selectedId && 'bg-background-secondary'
                    )}
                  >
                    {answer && <Strength value={answer.strength} />}
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function Basis({ option, noBasis }: { option: ResponseChoiceOption; noBasis: string }) {
  if (option.basis.length === 0) {
    return option.claim_wording ? <p className="text-text-primary">{noBasis}</p> : null;
  }
  return (
    <ul className="flex flex-col gap-0.5">
      {option.basis.map(({ quote, place, link }) => (
        <li key={`${place} ${quote}`}>
          Basis: “{quote}”,{' '}
          {link ? (
            <button
              type="button"
              className={cn(
                'rounded-sm text-left underline decoration-border-primary underline-offset-2 hover:text-text-primary',
                focusClass
              )}
              onClick={(event) =>
                event.currentTarget.dispatchEvent(
                  new CustomEvent(PATBEAM_VIEW_OPEN_LINK_EVENT, {
                    detail: { url: link },
                    bubbles: true,
                    cancelable: true,
                  })
                )
              }
            >
              {place}
            </button>
          ) : (
            <>{place} (quote not checked in the file)</>
          )}
        </li>
      ))}
    </ul>
  );
}

function Choice({
  choice,
  noBasis,
  value,
  onChange,
}: {
  choice: ResponseChoice;
  noBasis: string;
  value: string;
  onChange: (optionId: string) => void;
}) {
  const name = useId();
  return (
    <fieldset className="flex flex-col gap-1">
      <legend className="mb-1 text-[13px] font-medium leading-[18px] text-text-primary">
        {choice.question}
      </legend>
      {choice.options.map((option) => (
        <div
          key={option.id}
          className={cn('rounded-lg px-2.5 py-2', option.id === value && 'bg-background-secondary')}
        >
          <label className="flex cursor-pointer items-start gap-2 text-[13px] leading-[18px] text-text-primary">
            <input
              type="radio"
              name={name}
              checked={option.id === value}
              onChange={() => onChange(option.id)}
              className={cn('mt-0.5 size-3.5 flex-none', focusClass)}
            />
            <span>
              {option.label}
              {option.id === choice.suggested && (
                <span className="text-text-secondary"> (suggested)</span>
              )}
            </span>
          </label>
          <div className="ml-[22px] mt-1 flex flex-col gap-1 text-xs leading-[17px] text-text-secondary">
            {option.claim_wording && (
              <p className="text-text-primary [overflow-wrap:anywhere]">“{option.claim_wording}”</p>
            )}
            <p>{option.effect}</p>
            <Basis option={option} noBasis={noBasis} />
            {option.risks.map((risk) => (
              <p key={risk}>Risk: {risk}</p>
            ))}
          </div>
        </div>
      ))}
    </fieldset>
  );
}

function Lines({ title, lines }: { title: string; lines: readonly string[] }) {
  return (
    <div>
      <p className="font-medium text-text-primary">{title}</p>
      <ul className="mt-0.5 list-disc pl-4">
        {lines.map((line) => (
          <li key={line}>{line}</li>
        ))}
      </ul>
    </div>
  );
}

function PackageDetails({
  offer,
  pack,
  options,
  onOption,
}: {
  offer: PackageOffer;
  pack: OfferedPackage;
  options: Readonly<Record<string, string>>;
  onOption: (choiceId: string, optionId: string) => void;
}) {
  const words = WORDS[offer.kind];
  return (
    <div className="flex flex-col gap-3 border-t border-border-secondary px-3 py-3 text-xs leading-[17px] text-text-secondary">
      <Lines title={words.protection} lines={[pack.protection]} />
      {pack.requests && pack.requests.length > 0 && (
        <Lines title="Requests, in this order" lines={pack.requests} />
      )}
      {pack.choices.map((choice) => (
        <Choice
          key={choice.id}
          choice={choice}
          noBasis={words.noBasis}
          value={options[choice.id] ?? choice.suggested}
          onChange={(optionId) => onOption(choice.id, optionId)}
        />
      ))}
      <Lines
        title={words.answers}
        lines={pack.answers.map(({ point, how }) => {
          const title = offer.points.find(({ id }) => id === point)?.title ?? point;
          return title.endsWith('?') ? `${title} ${how}` : `${title}: ${how}`;
        })}
      />
      <Lines title="Advantages" lines={pack.advantages} />
      <Lines title="Risks" lines={pack.risks} />
      <Lines title={words.drafts} lines={pack.drafts} />
    </div>
  );
}

export interface ResponsePackagesProps {
  offer: PackageOffer;
  /** Sends the choice to the agent. Left out where the chat cannot take a message. */
  onChoose?: (message: string) => void;
}

/** The packages or plans of one offer. The attorney chooses, and only then the agent drafts. */
export function ResponsePackages({ offer, onChoose }: ResponsePackagesProps) {
  const { isAgentWorking, isReadOnly, sentTexts } = useResponseChat();
  const words = WORDS[offer.kind];
  const packageName = useId();
  const noteId = useId();

  const sentPackage = useMemo(() => {
    for (const text of sentTexts) {
      const sent = offer.packages.find((pack) => text.startsWith(selectionHeading(offer, pack)));
      if (sent) return sent;
    }
    return undefined;
  }, [offer, sentTexts]);

  const [selectedId, setSelectedId] = useState(sentPackage?.id ?? offer.recommendation.package);
  const [options, setOptions] = useState<Record<string, Record<string, string>>>({});
  const [extraIds, setExtraIds] = useState<string[]>(() =>
    offer.extras.filter(({ suggested }) => suggested).map(({ id }) => id)
  );
  const [note, setNote] = useState('');

  const choose = () =>
    onChoose?.(
      selectionMessage(offer, {
        packageId: selectedId,
        options: options[selectedId] ?? {},
        extraIds,
        note,
      })
    );

  return (
    <section
      aria-label={words.region}
      className="mt-3 flex flex-col gap-3 rounded-xl border border-border-secondary bg-background-primary p-3 font-sans"
    >
      <header>
        <h3 className="text-sm font-medium text-text-primary">{words.title}</h3>
        <p className="mt-0.5 text-xs leading-[17px] text-text-secondary">{offer.subject}</p>
        <DateNote offer={offer} />
        {offer.notes?.map((note) => (
          <p key={note} className="mt-0.5 text-xs leading-[17px] text-text-primary">
            {note}
          </p>
        ))}
        {offer.notRead.length > 0 && (
          <p className="mt-0.5 text-xs leading-[17px] text-text-primary">
            Not read: {offer.notRead.join(', ')}
          </p>
        )}
      </header>

      <Comparison offer={offer} selectedId={selectedId} />

      <p className="text-xs leading-[17px] text-text-secondary">
        PatBeam recommends {offer.recommendation.package}: {offer.recommendation.reason} This
        changes if: {offer.recommendation.unless}
      </p>

      <div role="radiogroup" aria-label={words.region} className="flex flex-col gap-2">
        {offer.packages.map((pack) => {
          const isSelected = pack.id === selectedId;
          return (
            <div
              key={pack.id}
              className={cn(
                'rounded-lg border',
                isSelected ? 'border-border-primary' : 'border-border-secondary'
              )}
            >
              <label className="flex cursor-pointer items-start gap-2 px-3 py-2.5">
                <input
                  type="radio"
                  name={packageName}
                  checked={isSelected}
                  onChange={() => setSelectedId(pack.id)}
                  className={cn('mt-0.5 size-3.5 flex-none', focusClass)}
                />
                <span className="min-w-0 text-[13px] leading-[18px] text-text-primary">
                  <span className="font-medium">
                    {pack.id}. {pack.name}
                  </span>
                  {pack.id === offer.recommendation.package && (
                    <span className="text-text-secondary"> (recommended)</span>
                  )}
                  <span className="mt-0.5 block text-xs leading-[17px] text-text-secondary">
                    {pack.summary}
                  </span>
                </span>
              </label>
              {isSelected && (
                <PackageDetails
                  offer={offer}
                  pack={pack}
                  options={options[pack.id] ?? {}}
                  onOption={(choiceId, optionId) =>
                    setOptions((current) => ({
                      ...current,
                      [pack.id]: { ...current[pack.id], [choiceId]: optionId },
                    }))
                  }
                />
              )}
            </div>
          );
        })}
      </div>

      {offer.extras.length > 0 && (
        <fieldset className="flex flex-col gap-1.5">
          <legend className="mb-1 text-[13px] font-medium text-text-primary">Also prepare</legend>
          {offer.extras.map((extra) => (
            <label
              key={extra.id}
              className="flex cursor-pointer items-start gap-2 text-[13px] leading-[18px] text-text-primary"
            >
              <input
                type="checkbox"
                checked={extraIds.includes(extra.id)}
                onChange={(event) =>
                  setExtraIds((current) =>
                    event.target.checked
                      ? [...current, extra.id]
                      : current.filter((id) => id !== extra.id)
                  )
                }
                className={cn('mt-0.5 size-3.5 flex-none', focusClass)}
              />
              <span>
                {extra.label}
                <span className="block text-xs leading-[17px] text-text-secondary">
                  {extra.why}
                </span>
              </span>
            </label>
          ))}
        </fieldset>
      )}

      {onChoose && !isReadOnly && (
        <div className="flex flex-col gap-2">
          <label htmlFor={noteId} className="text-[13px] font-medium text-text-primary">
            Your instructions (optional)
          </label>
          <textarea
            id={noteId}
            value={note}
            onChange={(event) => setNote(event.target.value)}
            rows={2}
            placeholder={words.placeholder}
            className={cn(
              'w-full resize-y rounded-lg border border-border-secondary bg-background-primary px-2.5 py-1.5 text-[13px] leading-[18px] text-text-primary placeholder:text-text-tertiary',
              focusClass
            )}
          />
          <div className="flex flex-wrap items-center gap-2">
            <Button type="button" size="sm" disabled={isAgentWorking} onClick={choose}>
              {words.button} {selectedId}
            </Button>
            <span role="status" className="text-xs leading-[17px] text-text-secondary">
              {isAgentWorking
                ? 'You can choose when the agent is done.'
                : sentPackage
                  ? `You chose ${words.pack} ${sentPackage.id}. You can still choose another one.`
                  : 'Nothing is drafted before you choose.'}
            </span>
          </div>
        </div>
      )}
    </section>
  );
}

/** The chooser below an accepted call of an offer tool, and nothing below any other call. */
export function ToolCallResponsePackages({
  toolName,
  toolArguments,
  toolResult,
  onChoose,
}: {
  toolName: string;
  toolArguments: unknown;
  toolResult: unknown;
  onChoose?: (message: string) => void;
}) {
  const offer = useMemo(
    () => offerFromToolCall(toolName, toolArguments, toolResult),
    [toolName, toolArguments, toolResult]
  );
  return offer ? <ResponsePackages offer={offer} onChoose={onChoose} /> : null;
}
