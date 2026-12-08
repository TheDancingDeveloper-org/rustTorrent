import { Component, type ErrorInfo, type ReactNode } from "react";

interface Props {
  children: ReactNode;
}

interface State {
  failed: boolean;
}

// Catches failures of lazily loaded routes (e.g. "Failed to fetch dynamically
// imported module" after a deploy) so the app shows a reload prompt instead
// of a blank page.
export class LazyRouteBoundary extends Component<Props, State> {
  state: State = { failed: false };

  static getDerivedStateFromError(): State {
    return { failed: true };
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error("Failed to render page", error, info.componentStack);
  }

  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <div className="p-6 text-center" role="alert">
        <p className="mb-3">
          This page failed to load. The app may have been updated.
        </p>
        <button
          type="button"
          className="px-3 py-1 rounded border"
          onClick={() => window.location.reload()}
        >
          Reload
        </button>
      </div>
    );
  }
}
