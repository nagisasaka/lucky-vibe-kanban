import { type ReactNode } from 'react';
import { useTranslation } from 'react-i18next';
import type { Detail } from './history';

function Section({
  heading,
  children,
}: {
  heading: string;
  children: ReactNode[];
}) {
  if (!children.length) return null;
  return (
    <section>
      <h3 className="mb-half font-medium text-high">{heading}</h3>
      <ul className="list-disc space-y-base pl-double marker:text-low">
        {children.map((child, i) => (
          <li key={i}>{child}</li>
        ))}
      </ul>
    </section>
  );
}

export function ManifestContent({ record }: { record: Detail }) {
  const { t } = useTranslation('common');
  return (
    <div className="max-w-[76ch] select-text space-y-double whitespace-pre-wrap leading-relaxed">
      <section>
        <h3 className="mb-half font-medium text-high">
          {t('changeHistory.goal')}
        </h3>
        <p>{record.goal}</p>
      </section>
      <Section heading={t('changeHistory.behavior')}>
        {record.behavioral_changes}
      </Section>
      <Section heading={t('changeHistory.structure')}>
        {record.architectural_changes}
      </Section>
      <Section heading={t('changeHistory.invariants')}>
        {record.invariants_affected}
      </Section>
      <Section heading={t('changeHistory.decisions')}>
        {record.decisions.map((d) => (
          <>
            <p className="text-high">{d.decision}</p>
            {d.rationale && <p>{d.rationale}</p>}
          </>
        ))}
      </Section>
      <Section heading={t('changeHistory.rejected')}>
        {record.rejected_alternatives.map((d) => (
          <>
            <p className="text-high">{d.alternative}</p>
            {d.reason && <p>{d.reason}</p>}
          </>
        ))}
      </Section>
      <Section heading={t('changeHistory.questions')}>
        {record.unresolved_questions}
      </Section>
      <Section heading={t('changeHistory.tests')}>
        {record.tests.map((test) => (
          <>
            <code className="text-xs">
              {test.result} {test.command}
            </code>
            {test.summary && <p>{test.summary}</p>}
          </>
        ))}
      </Section>
      <details>
        <summary className="cursor-pointer text-low">
          {t('changeHistory.files', { count: record.changed_path_count })}
        </summary>
        <pre className="whitespace-pre-wrap text-xs">
          {record.changed_paths.join('\n')}
        </pre>
      </details>
    </div>
  );
}
