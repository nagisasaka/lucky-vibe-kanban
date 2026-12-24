import { createContext, useContext, type ReactNode } from 'react';
import type { projectUtilitiesApi } from '@/shared/lib/projectUtilitiesApi';
type ProjectFiles = ReturnType<typeof projectUtilitiesApi>;
const Context = createContext<ProjectFiles | null>(null);
export function FileApiProvider({
  api,
  children,
}: {
  api: ProjectFiles;
  children: ReactNode;
}) {
  return <Context.Provider value={api}>{children}</Context.Provider>;
}
export const useFileApi = () => useContext(Context);
