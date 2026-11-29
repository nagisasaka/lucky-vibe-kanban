const commonWords = new Set([
  'local',
  'issue',
  'with',
  'from',
  'into',
  'using',
  'update',
  'add',
  'する',
  'ため',
  '対応',
  '実装',
  '修正',
  '確認',
  '追加',
  '既存',
  '更新',
  '変更',
]);

export function prepareGraphTerms(
  titles: Iterable<[string, string]>,
  locale: string
) {
  const segmenter = new Intl.Segmenter(locale, { granularity: 'word' });
  const byIssue = new Map<string, Set<string>>();
  const counts = new Map<string, number>();
  for (const [id, title] of titles) {
    const terms = new Set<string>();
    const text = title.normalize('NFKC').toLowerCase();
    const kana = /^[\p{Script=Katakana}ー]+$/u;
    const candidates = [
      ...Array.from(segmenter.segment(text)).flatMap(
        ({ segment, isWordLike }) =>
          isWordLike && !kana.test(segment) ? [segment] : []
      ),
      ...(text.match(/[\p{Script=Katakana}ー]+/gu) ?? []),
    ];
    for (const segment of candidates) {
      if (
        /^[\p{L}\p{N}][\p{L}\p{N}_+-]{1,39}$/u.test(segment) &&
        /\p{L}/u.test(segment) &&
        !commonWords.has(segment)
      ) {
        terms.add(segment);
      }
    }
    byIssue.set(id, terms);
    for (const term of terms) counts.set(term, (counts.get(term) ?? 0) + 1);
  }
  return { byIssue, counts };
}

export function graphTerms(
  index: ReturnType<typeof prepareGraphTerms>,
  ids: ReadonlySet<string>
) {
  const frequency = new Map<string, number>();
  for (const id of ids) {
    for (const term of index.byIssue.get(id) ?? []) {
      frequency.set(term, (frequency.get(term) ?? 0) + 1);
    }
  }
  return [...frequency]
    .flatMap(([term, count]) => {
      const total = index.counts.get(term)!;
      const coverage = count / ids.size;
      return count >= 2 && coverage >= 0.2 && total / index.byIssue.size < 0.25
        ? [{ term, score: coverage * Math.log(index.byIssue.size / total) }]
        : [];
    })
    .sort((a, b) => b.score - a.score || a.term.localeCompare(b.term))
    .slice(0, 3)
    .map(({ term }) => term);
}
