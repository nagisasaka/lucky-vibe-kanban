import { describe, expect, it } from 'vitest';
import { editorHref, editorFilePathFromDiff } from './externalEditors';

describe('external editor links', () => {
  it('uses the current browser host and leaves registered fixed hosts alone', () => {
    const template = 'vscode://vscode-remote/ssh-remote+<lvk_hostname>/repo';
    const fixed = editorHref(template, 'one.example');
    expect(fixed).toBe('vscode://vscode-remote/ssh-remote+one.example/repo');
    expect(editorHref(template, 'two.example')).toContain('+two.example/');
    expect(editorHref(fixed, 'two.example')).toBe(fixed);
  });
  it('converts diff paths to the same repo-relative convention as previews', () => {
    expect(editorFilePathFromDiff('repo/src/日本 語.ts')).toBe(
      'src/日本 語.ts'
    );
    expect(editorFilePathFromDiff('repo/repo/file')).toBe('repo/file');
    expect(editorFilePathFromDiff('invalid')).toBe('');
  });
});
