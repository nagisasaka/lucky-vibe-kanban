import { createFileRoute } from '@tanstack/react-router';

// The parent project route owns the shared board, graph and issue pane.
export const Route = createFileRoute('/_app/projects/$projectId/board')({
  component: () => null,
});
