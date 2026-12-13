import { useTranslation } from 'react-i18next';

export function LvkInstructionsEntry({ delivery }: { delivery: string[] }) {
  const { t } = useTranslation('common');
  return (
    <details
      className="my-half rounded border border-border text-sm"
      data-testid="lvk-instructions"
    >
      <summary className="cursor-pointer truncate px-base py-half text-low focus-visible:outline focus-visible:outline-2">
        {t('lvkInstructions.title')}
      </summary>
      <pre className="whitespace-pre-wrap break-words border-t border-border p-base font-ibm-plex-mono text-xs text-normal">
        {delivery.join('\n\n')}
      </pre>
    </details>
  );
}
