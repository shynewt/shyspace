import { useLayoutEffect } from "react";
import { SHORTCUTS } from "../../lib/shortcuts";
import { useWorkspaces } from "./Workspaces";

/**
 * Ctrl/⌘+1…9 shows a workspace by its place in the rail, on every screen with one. Not from a dialog: leaving would
 * close it with what's typed in it.
 */
export function useWorkspaceKeys(): void {
  const { workspaces, select } = useWorkspaces();
  useLayoutEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      if (SHORTCUTS.find((shortcut) => shortcut.matches(event))?.id !== "workspace") return;
      event.preventDefault();
      if (document.querySelector("[data-modal]")) return;
      const chosen = workspaces[Number(event.code.slice("Digit".length)) - 1];
      if (chosen) select(chosen.workspace_id);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [workspaces, select]);
}
