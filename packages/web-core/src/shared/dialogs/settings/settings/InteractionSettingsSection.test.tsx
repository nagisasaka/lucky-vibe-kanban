import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { createInstance } from 'i18next';
import { renderToStaticMarkup } from 'react-dom/server';
import { I18nextProvider } from 'react-i18next';
import { describe, it, expect } from 'vitest';
import ja from '@/i18n/locales/ja.json';
import { InteractionSettingsSection } from './InteractionSettingsSection';
import { SettingsDirtyProvider } from './SettingsDirtyContext';

describe('Interaction Editor', () => {
  it('shows both instruction timings, editable empty defaults, the effective value and refresh guidance', async () => {
    const i18n = createInstance();
    await i18n.init({ lng: 'ja', resources: { ja: ja.translations } });
    const client = new QueryClient();
    client.setQueryData(['interaction-settings'], {
      revision: 3,
      entries: [
        { function: 'get_run', timing: 'before', standard: '', content: '' },
        {
          function: 'get_run',
          timing: 'after',
          standard: 'Standard',
          content: 'Custom',
        },
      ],
    });
    const markup = renderToStaticMarkup(
      <I18nextProvider i18n={i18n}>
        <QueryClientProvider client={client}>
          <SettingsDirtyProvider>
            <InteractionSettingsSection />
          </SettingsDirtyProvider>
        </QueryClientProvider>
      </I18nextProvider>
    );
    expect(markup).toContain('get_run');
    expect(markup).toContain('Pre-call Instructions');
    expect(markup).toContain('Post-call Instructions');
    expect(markup.match(/<textarea/g)).toHaveLength(2);
    expect(markup).toContain('Standard');
    expect(markup).toContain('Custom');
    expect(markup).toContain('>無効<');
    expect(markup).toContain('>上書き<');
    expect(markup).toContain('標準値に戻す');
    expect(markup).toContain('ツール一覧の更新');
    expect(markup).toContain('CSVを読み込む');
    expect(markup).toContain('CSVを書き出す');
  });
});
