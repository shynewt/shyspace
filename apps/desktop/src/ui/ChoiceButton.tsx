import { ChevronRight } from "lucide-react";
import type { ReactNode } from "react";

/** A thin, full-width way to another screen: an icon, what it does, and an arrow. */
export function ChoiceButton({ icon, onClick, children }: { icon: ReactNode; onClick: () => void; children: string }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="group flex w-full items-center gap-3 rounded-xl border border-line bg-surface px-3 py-2.5 text-left shadow-card transition-colors hover:border-accent/50 hover:bg-accent-soft/40"
    >
      <span className="grid size-7 shrink-0 place-items-center rounded-lg bg-accent-soft text-accent-text">{icon}</span>
      <span className="min-w-0 flex-1 font-medium">{children}</span>
      <ChevronRight
        size={16}
        aria-hidden
        className="shrink-0 text-decorative transition-transform group-hover:translate-x-0.5"
      />
    </button>
  );
}
