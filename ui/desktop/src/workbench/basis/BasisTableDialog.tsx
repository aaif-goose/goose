import { useState } from 'react';
import type { BasisTable, BasisTableRow, BasisWords } from '@patbeam/craft';
import { cn } from '../../utils';
import { Button } from '../../components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '../../components/ui/dialog';

const cellClass = 'border border-border-secondary px-2.5 py-2 text-left align-top';

function Amendment({ row, words }: { row: BasisTableRow; words: BasisWords }) {
  const { before, added, after, deleted } = row;
  const struck = <del className="text-text-secondary">{deleted.join(' … ')}</del>;
  if (!added)
    return (
      <>
        {words.deleted} {struck}
      </>
    );
  return (
    <>
      {before}
      <ins className="underline underline-offset-2">{added}</ins>
      {after}
      {deleted.length > 0 && (
        <span className="mt-1 block">
          {words.replaces} {struck}
        </span>
      )}
    </>
  );
}

export interface BasisTableDialogProps {
  table: BasisTable;
  sourceName: string;
  onMake: () => Promise<boolean>;
  onClose: () => void;
}

/** Shows the table before the Word file is made. */
export function BasisTableDialog({ table, sourceName, onMake, onClose }: BasisTableDialogProps) {
  const { words } = table;
  const [isMaking, setIsMaking] = useState(false);
  const make = async () => {
    setIsMaking(true);
    if (await onMake()) onClose();
    else setIsMaking(false);
  };
  return (
    <Dialog open onOpenChange={(open) => !open && !isMaking && onClose()}>
      <DialogContent className="flex max-h-[85vh] flex-col sm:max-w-3xl">
        <DialogHeader>
          <DialogTitle>Basis table</DialogTitle>
          <DialogDescription>
            PatBeam makes a new Word file beside the claims. Application as filed: {sourceName}
          </DialogDescription>
        </DialogHeader>
        <div className="min-h-0 flex-1 overflow-auto">
          <table className="w-full border-collapse text-[13px] leading-[19px] text-text-primary [overflow-wrap:anywhere]">
            <thead className="bg-background-secondary">
              <tr>
                <th className={cn(cellClass, 'whitespace-nowrap')}>{words.claim}</th>
                <th className={cn(cellClass, 'w-[41%]')}>{words.amendment}</th>
                <th className={cn(cellClass, 'w-[41%]')}>{words.basis}</th>
              </tr>
            </thead>
            <tbody>
              {table.rows.map((row, index) => (
                <tr key={index}>
                  <td className={cn(cellClass, 'whitespace-nowrap')}>{row.claim ?? '–'}</td>
                  <td className={cellClass}>
                    <Amendment row={row} words={words} />
                  </td>
                  <td className={cellClass}>
                    {row.basis ? (
                      row.basis.map(({ quote, place }, at) => (
                        <div key={at} className={at > 0 ? 'mt-2' : undefined}>
                          {words.quote(quote)}
                          <span className="mt-0.5 block text-text-secondary">{place}</span>
                        </div>
                      ))
                    ) : row.isClaimDeleted ? (
                      words.claimDeleted
                    ) : (
                      <strong className="font-medium">{words.basisToAdd}</strong>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          {table.notes.length > 0 && (
            <ul className="mt-3 list-disc pl-5 text-[13px] leading-[19px] text-text-primary">
              {table.notes.map((note) => (
                <li key={note}>{note}</li>
              ))}
            </ul>
          )}
        </div>
        <DialogFooter>
          <Button type="button" variant="outline" disabled={isMaking} onClick={onClose}>
            Close
          </Button>
          <Button type="button" disabled={isMaking} onClick={() => void make()}>
            {isMaking ? 'Making…' : 'Make Word file'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
