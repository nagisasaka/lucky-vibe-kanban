import { createFileRoute } from '@tanstack/react-router';

// The parent route keeps the shared Project shell mounted.
export const Route = createFileRoute(
  '/_app/projects/$projectId/change-history'
)({
  component: () => null,
});
