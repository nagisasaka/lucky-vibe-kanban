/** Match the Board's Unicode whitespace trim and ASCII case comparison. */
export function projectTagComparisonName(name: string): string {
  return name
    .replace(/^\p{White_Space}+|\p{White_Space}+$/gu, '')
    .replace(/[A-Z]/g, (letter) => letter.toLowerCase());
}

/** Reserved classification label; never an authorization or execution signal. */
export function isSystemTag(tag: { name: string }): boolean {
  return projectTagComparisonName(tag.name) === 'system';
}
