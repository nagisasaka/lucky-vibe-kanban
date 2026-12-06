import { useMemo } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { BoardMember } from 'shared/types';
import { useAuth } from '@/shared/hooks/auth/useAuth';
import { listBoardMembers } from '@/shared/lib/api';

// Existing avatar and card components accept a name in first_name.
export type BoardMemberProfile = BoardMember & { first_name: string };

export function useBoardMembers(enabled = true) {
  const { isSignedIn, userId } = useAuth();
  const { data, isLoading } = useQuery({
    queryKey: ['board-members', userId],
    queryFn: listBoardMembers,
    enabled: enabled && isSignedIn && Boolean(userId),
    staleTime: 5 * 60 * 1000,
  });
  const membersWithProfilesById = useMemo(() => {
    const members = new Map<string, BoardMemberProfile>();
    for (const member of data ?? []) {
      members.set(member.user_id, {
        ...member,
        first_name: member.display_name,
      });
    }
    return members;
  }, [data]);
  return { membersWithProfilesById, isLoading };
}
