import { createState } from 'lexical';

export const markdownMarks = createState('markdownMarks', {
  parse: (value) => (typeof value === 'number' ? value : 0),
});

export const markdownImageSource = createState('markdownImageSource', {
  parse: (value) => value === true,
});
