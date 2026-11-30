import { Component, type ErrorInfo, type ReactNode } from 'react';
import { CrashScreen } from '@vibe/ui/components/CrashScreen';

type State = {
  failure: { error: unknown; componentStack?: string | null } | null;
};

export class AppErrorBoundary extends Component<
  { children: ReactNode },
  State
> {
  state: State = { failure: null };

  static getDerivedStateFromError(error: unknown): State {
    return { failure: { error } };
  }

  componentDidCatch(error: unknown, { componentStack }: ErrorInfo) {
    console.error('LVK failed to render', error, componentStack);
    this.setState({ failure: { error, componentStack } });
  }

  render() {
    const { failure } = this.state;
    if (failure) {
      return (
        <CrashScreen
          error={failure.error instanceof Error ? failure.error : undefined}
          componentStack={failure.componentStack}
        />
      );
    }
    return this.props.children;
  }
}
