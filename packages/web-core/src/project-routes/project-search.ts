import { zodValidator } from '@tanstack/zod-adapter';
import { z } from 'zod';
import { readPushTarget } from '@/shared/components/web-push/pushTarget';

export const projectSearchSchema = z.object({
  // Preserve malformed IDs so the board can explain why the link cannot apply.
  issue: z.unknown().optional(),
  issues: z.unknown().optional(),
  title: z.unknown().optional(),
  scope: z.string().optional(),
  session_id: z.string().optional(),
  agent_run_id: z.string().uuid().optional(),
  push_target: z
    .string()
    .refine((value) => readPushTarget(value) !== null)
    .optional()
    .catch(undefined),
});

export type ProjectSearch = z.infer<typeof projectSearchSchema>;

export const projectSearchValidator = zodValidator(projectSearchSchema);
