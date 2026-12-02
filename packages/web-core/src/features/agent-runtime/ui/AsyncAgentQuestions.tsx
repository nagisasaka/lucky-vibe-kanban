import { useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import type { AsyncAgentQuestion } from '../model/asyncAgentQuestions';

interface SavedAnswers {
  drafts: Record<string, string>;
  answered: string[];
}

function readAnswers(key: string): SavedAnswers {
  try {
    const saved = JSON.parse(localStorage.getItem(key) ?? 'null');
    if (
      saved &&
      typeof saved.drafts === 'object' &&
      saved.drafts !== null &&
      Array.isArray(saved.answered)
    ) {
      return {
        drafts: Object.fromEntries(
          Object.entries(saved.drafts).filter(
            (entry) => typeof entry[1] === 'string'
          )
        ) as Record<string, string>,
        answered: saved.answered.filter(
          (value: unknown): value is string => typeof value === 'string'
        ),
      };
    }
  } catch {
    /* Storage is optional; answering must still work. */
  }
  return { drafts: {}, answered: [] };
}

/** Mount with a session/host key so late answers cannot alter another inbox. */
export function AsyncAgentQuestions({
  questions,
  expandForNotification = false,
  scope,
  disabled,
  onAnswer,
}: {
  questions: AsyncAgentQuestion[];
  expandForNotification?: boolean;
  scope: string;
  disabled: boolean;
  onAnswer: (
    question: AsyncAgentQuestion,
    answer: string,
    retryUnconfirmed: boolean
  ) => Promise<void>;
}) {
  const { t, i18n } = useTranslation('common');
  const storageKey = `lvk:async-questions:${scope}`;
  const [saved, setSaved] = useState(() => readAnswers(storageKey));
  const savedRef = useRef(saved);
  const [expandedByUser, setExpanded] = useState<boolean>();
  const [submitting, setSubmitting] = useState<string | null>(null);
  const submissionLock = useRef(false);
  const [unconfirmed, setUnconfirmed] = useState(false);
  const [errorDetail, setErrorDetail] = useState<string | null>(null);
  const pending = questions.filter(
    (question) => !saved.answered.includes(question.id)
  );

  const expanded = expandedByUser ?? expandForNotification;

  const save = (next: SavedAnswers) => {
    savedRef.current = next;
    setSaved(next);
    try {
      localStorage.setItem(storageKey, JSON.stringify(next));
    } catch {
      /* In-memory fallback. */
    }
  };
  const submit = async (question: AsyncAgentQuestion) => {
    const answer = savedRef.current.drafts[question.id]?.trim();
    if (!answer || disabled || submissionLock.current) return;
    submissionLock.current = true;
    setSubmitting(question.id);
    setUnconfirmed(false);
    setErrorDetail(null);
    try {
      await onAnswer(question, answer, !!question.delivery_status);
      // Only an accepted delivery consumes a question. Failed sends retain the draft.
      const next = {
        ...savedRef.current,
        drafts: { ...savedRef.current.drafts },
        answered: [...savedRef.current.answered, question.id],
      };
      delete next.drafts[question.id];
      save(next);
    } catch (error) {
      setErrorDetail(error instanceof Error ? error.message : String(error));
      setUnconfirmed(true);
    } finally {
      submissionLock.current = false;
      setSubmitting(null);
    }
  };

  if (!pending.length) return null;
  return (
    <section
      className="rounded-sm border border-border bg-panel text-normal"
      aria-label={t('asyncQuestions.title')}
    >
      <button
        type="button"
        className="w-full px-base py-half text-left"
        aria-expanded={expanded}
        onClick={() => setExpanded(!expanded)}
      >
        {t('asyncQuestions.pending', {
          count: pending.length,
          formattedCount: new Intl.NumberFormat(
            i18n.resolvedLanguage || i18n.language
          ).format(pending.length),
        })}
      </button>
      {expanded && (
        <div className="max-h-72 space-y-base overflow-y-auto p-base">
          <p className="text-sm text-low">{t('asyncQuestions.description')}</p>
          {pending.map((question) => (
            <div key={question.id} className="space-y-half">
              <label className="block" htmlFor={`async-answer-${question.id}`}>
                {question.title}
              </label>
              {question.delivery_status && (
                <p role="status">{t('asyncQuestions.retryWarning')}</p>
              )}
              <div className="flex flex-wrap gap-half">
                {question.options.map((option, index) => (
                  <button
                    type="button"
                    key={index}
                    className="rounded-sm border border-border px-base py-half text-sm hover:bg-secondary"
                    aria-pressed={saved.drafts[question.id] === option}
                    disabled={submitting === question.id}
                    onClick={() =>
                      save({
                        ...savedRef.current,
                        drafts: {
                          ...savedRef.current.drafts,
                          [question.id]: option,
                        },
                      })
                    }
                  >
                    {option}
                  </button>
                ))}
              </div>
              <textarea
                id={`async-answer-${question.id}`}
                className="w-full rounded-sm border border-border bg-primary p-half"
                placeholder={t('asyncQuestions.placeholder')}
                value={saved.drafts[question.id] ?? ''}
                disabled={submitting === question.id}
                onChange={(event) =>
                  save({
                    ...savedRef.current,
                    drafts: {
                      ...savedRef.current.drafts,
                      [question.id]: event.target.value,
                    },
                  })
                }
              />
              <button
                type="button"
                className="rounded-sm border border-border px-base py-half disabled:opacity-50"
                disabled={
                  disabled ||
                  submitting !== null ||
                  !saved.drafts[question.id]?.trim()
                }
                onClick={() => void submit(question)}
              >
                {submitting === question.id
                  ? t('asyncQuestions.sending')
                  : question.delivery_status
                    ? t('asyncQuestions.retry')
                    : t('asyncQuestions.send')}
              </button>
            </div>
          ))}
          {unconfirmed && (
            <p role="alert" className="text-error">
              {t('asyncQuestions.deliveryUnconfirmed')} {errorDetail}
            </p>
          )}
        </div>
      )}
    </section>
  );
}
