import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useTranslation } from 'react-i18next';
import type { PendingAgentQuestion } from 'shared/types';
import { agentRunsApi } from '@/shared/lib/agentRunApi';
import type { AsyncAgentQuestion } from '@/features/agent-runtime/model/asyncAgentQuestions';

export function useSessionAsyncQuestions(sessionId: string | undefined) {
  const { t } = useTranslation('common');
  const queryClient = useQueryClient();
  const queryKey = ['agent-questions', sessionId];
  const { data: pendingAsyncQuestions } = useQuery({
    queryKey,
    queryFn: () => agentRunsApi.pendingQuestions(sessionId!),
    enabled: !!sessionId,
    refetchInterval: 3000,
  });

  async function answerQuestion(question: AsyncAgentQuestion, answer: string) {
    if (!sessionId) throw new Error(t('asyncQuestions.sendFailed'));
    try {
      await agentRunsApi.answerQuestion(
        sessionId,
        question.id,
        answer,
        question.retry_of
      );
      // An inactive Session won't refetch on invalidation. Cancel its earlier
      // poll before updating the cache so a late result can't restore the question.
      await queryClient.cancelQueries({ queryKey, exact: true });
      queryClient.setQueryData<PendingAgentQuestion[]>(queryKey, (current) =>
        current?.filter((item) => item.id !== question.id)
      );
    } finally {
      await queryClient.invalidateQueries({ queryKey, exact: true });
    }
  }

  return { pendingAsyncQuestions, answerQuestion };
}
