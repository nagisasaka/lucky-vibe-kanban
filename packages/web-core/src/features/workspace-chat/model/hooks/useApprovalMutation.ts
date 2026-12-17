import type { ResponseTarget } from '@/shared/lib/agentRunApi';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import type { QuestionAnswer } from 'shared/types';
import {
  canonicalAgentControls,
  serializeCanonicalInputAnswers,
} from '../canonicalAgentControls';

interface ApproveParams {
  approvalId: string;
  agentRunId: string;
  target: ResponseTarget;
}

interface DenyParams extends ApproveParams {
  reason?: string;
}

interface AnswerParams {
  agentRunId: string;
  target: ResponseTarget;
  inputId: string;
  answers: QuestionAnswer[];
}

export function useApprovalMutation() {
  const client = useQueryClient();
  const onSettled = () =>
    client.invalidateQueries({ queryKey: ['response-status'] });
  const approveMutation = useMutation({
    retry: false,
    onSettled,
    mutationFn: ({ approvalId, agentRunId, target }: ApproveParams) =>
      canonicalAgentControls.approve(agentRunId, approvalId, target),
    onError: (err) => {
      console.error('Failed to approve:', err);
    },
  });

  const denyMutation = useMutation({
    retry: false,
    onSettled,
    mutationFn: ({ approvalId, agentRunId, target, reason }: DenyParams) =>
      canonicalAgentControls.deny(agentRunId, approvalId, target, reason),
    onError: (err) => {
      console.error('Failed to deny:', err);
    },
  });

  const answerMutation = useMutation({
    retry: false,
    onSettled,
    mutationFn: ({ agentRunId, inputId, target, answers }: AnswerParams) =>
      canonicalAgentControls.submitInput(
        agentRunId,
        inputId,
        target,
        serializeCanonicalInputAnswers(answers)
      ),
    onError: (err) => {
      console.error('Failed to answer:', err);
    },
  });

  return {
    approve: approveMutation.mutate,
    approveAsync: approveMutation.mutateAsync,
    deny: denyMutation.mutate,
    denyAsync: denyMutation.mutateAsync,
    answer: answerMutation.mutate,
    answerAsync: answerMutation.mutateAsync,
    isApproving: approveMutation.isPending,
    isDenying: denyMutation.isPending,
    isAnswering: answerMutation.isPending,
    isResponding:
      approveMutation.isPending ||
      denyMutation.isPending ||
      answerMutation.isPending,
    approveError: approveMutation.error,
    denyError: denyMutation.error,
    answerError: answerMutation.error,
    reset: () => {
      approveMutation.reset();
      denyMutation.reset();
      answerMutation.reset();
    },
  };
}
