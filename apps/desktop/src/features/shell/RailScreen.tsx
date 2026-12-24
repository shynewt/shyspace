import { motion } from "motion/react";
import { type ReactNode, useRef } from "react";
import { useFocusOnMount } from "../../lib/useFocusOnMount";
import { tweens } from "../../ui";
import { useWorkspaceKeys } from "./useWorkspaceKeys";
import { WorkspaceRail } from "./WorkspaceRail";

/** The rail beside a screen about a workspace whose content can't show: it won't open, is hidden or is being deleted. */
export function RailScreen({ children }: { children: ReactNode }) {
  const screen = useRef<HTMLDivElement>(null);
  useFocusOnMount(screen);
  useWorkspaceKeys();
  return (
    <div className="flex h-full bg-bg">
      <WorkspaceRail shownRemoval={null} />
      <motion.div
        ref={screen}
        tabIndex={-1}
        className="min-w-0 flex-1 bg-surface outline-none"
        initial={{ opacity: 0 }}
        animate={{ opacity: 1 }}
        transition={tweens.base}
      >
        {children}
      </motion.div>
    </div>
  );
}
