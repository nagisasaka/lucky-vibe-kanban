import { create } from 'zustand';

type ProjectView =
  | 'kanban'
  | 'kanban-graph'
  | 'change-history'
  | 'design-notes';
interface ProjectViewState {
  projectViews: Record<string, ProjectView>;
  wikiProject: string | null;
  integrationProject: string | null;
  integrationSelection: {
    projectId: string;
    workspaceId: string;
    repositoryId: string;
  } | null;
  openWorkspaceIntegration: (selection: {
    projectId: string;
    workspaceId: string;
    repositoryId: string;
  }) => void;
  clearIntegrationSelection: () => void;
  setProjectView: (project: string, view: ProjectView) => void;
  setIntegrationProject: (project: string | null) => void;
}
export const useProjectViewStore = create<ProjectViewState>((set) => ({
  projectViews: {},
  wikiProject: null,
  integrationProject: null,
  integrationSelection: null,
  openWorkspaceIntegration: (integrationSelection) =>
    set({
      integrationSelection,
      integrationProject: integrationSelection.projectId,
    }),
  clearIntegrationSelection: () => set({ integrationSelection: null }),
  setProjectView: (project, view) =>
    set((s) => ({ projectViews: { ...s.projectViews, [project]: view } })),
  setIntegrationProject: (integrationProject) => set({ integrationProject }),
}));
