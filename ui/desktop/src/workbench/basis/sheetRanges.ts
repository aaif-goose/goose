/** "12 to 14, 20" */
export function sheetRanges(sheets: readonly number[]): string {
  const ranges: [number, number][] = [];
  for (const sheet of sheets) {
    const last = ranges.at(-1);
    if (last && sheet === last[1] + 1) last[1] = sheet;
    else ranges.push([sheet, sheet]);
  }
  return ranges.map(([from, to]) => (from === to ? `${from}` : `${from} to ${to}`)).join(', ');
}
