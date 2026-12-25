import { ChevronRight } from "lucide-react";
import type { ReactNode } from "react";
import { Badge } from "./Badge";
import { cx } from "./cx";

/**
 * A full-width way to another screen: an icon, what it does, and an arrow.
 * With `detail`, a card for picking between two ways, saying what each means.
 */
export function ChoiceButton({
  icon,
  badge,
  detail,
  disabled = false,
  onClick,
  children,
}: {
  icon: ReactNode;
  badge?: string;
  detail?: string;
  disabled?: boolean;
  onClick: () => void;
  children: string;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className={cx(
        "group flex w-full gap-3 rounded-xl border border-line text-left transition-colors",
        "enabled:hover:border-accent/50 enabled:hover:bg-accent-soft/40 disabled:cursor-not-allowed disabled:opacity-55",
        detail ? "items-start bg-bg p-3.5" : "items-center bg-surface px-3 py-2.5 shadow-card",
      )}
    >
      <span
        className={cx(
          "grid shrink-0 place-items-center rounded-lg bg-accent-soft text-accent-text",
          detail ? "size-9" : "size-7",
        )}
      >
        {icon}
      </span>
      <span className="min-w-0 flex-1">
        <span className="flex items-center gap-2 font-medium">
          {children}
          {badge && <Badge>{badge}</Badge>}
        </span>
        {detail && <span className="mt-1 block text-sm leading-relaxed text-muted">{detail}</span>}
      </span>
      <ChevronRight
        size={16}
        aria-hidden
        className={cx(
          "shrink-0 text-decorative transition-transform group-enabled:group-hover:translate-x-0.5",
          detail && "mt-2.5",
        )}
      />
    </button>
  );
}
