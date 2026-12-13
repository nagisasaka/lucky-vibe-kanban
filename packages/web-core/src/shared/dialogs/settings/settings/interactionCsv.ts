import type { InteractionEntry } from 'shared/types';

export interface InteractionEdit {
  entry: InteractionEntry;
  content: string | null;
}

export function instructionMode(content: string | null) {
  if (content === null) return 'default';
  return content === '' ? 'disabled' : 'override';
}

const header = ['function', 'timing', 'mode', 'content'];

export function exportInteractionCsv(entries: InteractionEntry[]) {
  const rows = entries.map(({ function: name, timing, content }) =>
    [name, timing, instructionMode(content), content ?? '']
      .map((value) => `"${value.replaceAll('"', '""')}"`)
      .join(',')
  );
  return [header.join(','), ...rows, ''].join('\r\n');
}

export class InteractionCsvError extends Error {
  constructor(
    readonly reason:
      | 'format'
      | 'header'
      | 'unknown'
      | 'duplicate'
      | 'invalid'
      | 'encoding',
    readonly row: number
  ) {
    super(`${reason} (${row})`);
  }
}

// Consume a whole field, then require a separator (or EOF). Line endings
// inside quotes are part of the instruction and must survive a round trip.
function* readRows(text: string) {
  let record = 1;
  const field = /"((?:[^"]|"")*)"|([^",\r\n]*)/y;
  let row: string[] = [];
  let index = 0;
  while (index < text.length || row.length) {
    field.lastIndex = index;
    const match = field.exec(text)!;
    row.push(match[1]?.replaceAll('""', '"') ?? match[2]);
    index = field.lastIndex;
    const separator = text[index++];
    if (separator === ',') {
      if (row.length === header.length)
        throw new InteractionCsvError('invalid', record);
      continue;
    }
    if (separator === '\r' && text[index] === '\n') index++;
    if (separator !== undefined && separator !== '\n' && separator !== '\r') {
      throw new InteractionCsvError('format', record);
    }
    yield row;
    record++;
    row = [];
  }
}

export function previewInteractionCsv(
  bytes: ArrayBuffer,
  entries: InteractionEntry[]
): InteractionEdit[] {
  let text: string;
  try {
    text = new TextDecoder('utf-8', { fatal: true }).decode(bytes);
  } catch {
    throw new InteractionCsvError('encoding', 1);
  }
  const rows = readRows(text);
  const columns = rows.next().value || [];
  if (
    columns.length !== header.length ||
    !header.every((value, i) => columns[i] === value)
  ) {
    throw new InteractionCsvError('header', 1);
  }
  const seen = new Set<InteractionEntry>();
  const edits: InteractionEdit[] = [];
  let record = 1;
  for (const row of rows) {
    record++;
    const [name, timing, mode, value] = row;
    if (
      row.length !== 4 ||
      !['before', 'after'].includes(timing) ||
      !['default', 'disabled', 'override'].includes(mode) ||
      (mode === 'override') !== Boolean(value)
    ) {
      throw new InteractionCsvError('invalid', record);
    }
    const entry = entries.find(
      (item) => item.function === name && item.timing === timing
    );
    if (!entry) throw new InteractionCsvError('unknown', record);
    if (seen.has(entry)) throw new InteractionCsvError('duplicate', record);
    seen.add(entry);
    const content = mode === 'default' ? null : value;
    if (content !== entry.content) edits.push({ entry, content });
  }
  return edits;
}
