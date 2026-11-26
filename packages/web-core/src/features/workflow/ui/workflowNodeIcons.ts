import {
  Bot,
  GitBranch,
  Layers,
  Play,
  Square,
  User,
  type LucideIcon,
} from 'lucide-react';
import type { WorkflowNodeKind } from '../model/workflowGraph';

const NODE_ICONS: Record<WorkflowNodeKind, LucideIcon> = {
  start: Play,
  end: Square,
  agent: Bot,
  condition: GitBranch,
  human_gate: User,
  transform: Layers,
};

export function getWorkflowNodeIcon(kind: WorkflowNodeKind): LucideIcon {
  return NODE_ICONS[kind];
}
