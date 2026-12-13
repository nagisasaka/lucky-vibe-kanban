import { useTranslation } from 'react-i18next';
import type { IntegrationPayload } from 'shared/types';

export function IntegrationCandidateCommits({
  payload,
}: {
  payload: IntegrationPayload;
}) {
  const { t } = useTranslation('common');
  const request = payload.publication_request;
  if (!request) return null;
  // Before publication intent, a historical Wiki request may only identify
  // the worker HEAD. It does not establish the projected Wiki commit.
  const wiki =
    (payload.published || payload.publication_intent) && request.wiki_commit;
  return (
    <>
      <p className="break-all">
        {t('integrationFacts.code')}: <code>{request.code_commit}</code>
      </p>
      {wiki && (
        <p className="break-all">
          {t('integrationFacts.wiki')}: <code>{wiki}</code>
        </p>
      )}
    </>
  );
}
