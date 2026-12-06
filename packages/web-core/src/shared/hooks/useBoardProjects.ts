import { PROJECT_MUTATION, PROJECTS_SHAPE } from 'shared/remote-types';
import { useAuth } from '@/shared/hooks/auth/useAuth';
import { useShape } from '@/shared/integrations/electric/hooks';

const projectParams = {};

export function useBoardProjects({ enabled = true } = {}) {
  const { isSignedIn } = useAuth();
  return useShape(PROJECTS_SHAPE, projectParams, {
    enabled: enabled && isSignedIn,
    mutation: PROJECT_MUTATION,
  });
}
