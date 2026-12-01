import { describe, expect, it } from 'vitest';
import {
  getLanguageSelection,
  matchUiLocale,
  resolveUiLocale,
} from './languages';

describe('browser UI locale resolution', () => {
  it.each([
    ['en-US', 'en'],
    ['ja-JP', 'ja'],
    ['fr-CA', 'fr'],
    ['es-MX', 'es'],
    ['ko-KR', 'ko'],
    ['zh', 'zh-Hans'],
    ['zh-CN', 'zh-Hans'],
    ['zh-TW', 'zh-Hant'],
    ['zh-HK', 'zh-Hant'],
    ['zh-MO', 'zh-Hant'],
    ['zh-Hant-TW', 'zh-Hant'],
    ['zh-Hans-CN', 'zh-Hans'],
    ['ja_JP', 'ja'],
    ['zh-Hans-TW', 'zh-Hans'],
    ['zh-Hant-CN', 'zh-Hant'],
    ['qaa', 'en'],
    ['a', 'en'],
  ])('resolves %s to %s', (input, expected) => {
    expect(resolveUiLocale(input)).toBe(expected);
  });
});

it('prefers exact regional dictionaries and only compatible scripts', () => {
  expect(matchUiLocale('PT-br', ['pt', 'pt-BR'])).toBe('pt-BR');
  expect(matchUiLocale('pt-BR', ['pt'])).toBe('pt');
  expect(matchUiLocale('pt-BR', ['pt-PT'])).toBeUndefined();
  expect(matchUiLocale('pt', ['pt-BR'])).toBe('pt-BR');
  expect(matchUiLocale('de', ['de-DE'])).toBe('de-DE');
  expect(matchUiLocale('DE_de', ['de', 'de-DE'])).toBe('de-DE');
  expect(matchUiLocale('zh-TW', ['zh', 'zh-Hans'])).toBeUndefined();
  expect(matchUiLocale('zh-Hant', ['zh-CN', 'zh-Hans'])).toBeUndefined();
  expect(matchUiLocale('zh-Hant-HK', ['zh-HK'])).toBe('zh-HK');
});

it('adds only the unavailable current value and displays its effective language', () => {
  const unavailable = (tag: string, language: string) => `${tag} (${language})`;
  const unknown = getLanguageSelection('qaa', 'Browser', unavailable);
  expect(unknown.value).toBe('qaa');
  expect(unknown.options.at(-1)).toEqual({
    value: 'qaa',
    label: 'qaa (English)',
  });
  const regional = getLanguageSelection('ja-JP', 'Browser', unavailable);
  expect(regional.options.at(-1)).toEqual({
    value: 'ja-JP',
    label: 'ja-JP (日本語)',
  });
  const variant = getLanguageSelection('ZH-hant', 'Browser', unavailable);
  expect(variant.value).toBe('zh-Hant');
  expect(variant.options.some(({ value }) => value === 'ZH-hant')).toBe(false);
});
