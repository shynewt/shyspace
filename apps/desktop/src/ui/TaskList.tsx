import { Check, X } from "lucide-react";
import { cx } from "./cx";
import { Spinner } from "./Spinner";

export type TaskState = "waiting" | "doing" | "done" | "failed";

const STATE_NAMES: Record<TaskState, string> = {
  waiting: "not started",
  doing: "in progress",
  done: "done",
  failed: "failed",
};

/** What the app is doing by itself, one thing after another, and how far it is. */
export function TaskList({ label, tasks }: { label: string; tasks: Array<{ name: string; state: TaskState }> }) {
  return (
    <ol aria-label={label} className="flex flex-col gap-1 rounded-xl border border-line bg-bg p-2">
      {tasks.map(({ name, state }) => (
        <li
          key={name}
          className={cx(
            "flex items-center gap-2.5 rounded-lg px-2 py-1.5 text-sm",
            state === "waiting" && "text-muted",
            state === "doing" && "bg-surface font-medium shadow-card",
            state === "failed" && "font-medium text-danger-text",
          )}
        >
          <span aria-hidden className="grid size-5 shrink-0 place-items-center">
            {state === "waiting" && <span className="size-1.5 rounded-full bg-surface-3" />}
            {state === "doing" && <Spinner size={15} />}
            {state === "done" && (
              <span className="grid size-5 place-items-center rounded-full bg-success text-on-accent">
                <Check size={12} />
              </span>
            )}
            {state === "failed" && (
              <span className="grid size-5 place-items-center rounded-full bg-danger text-on-accent">
                <X size={12} />
              </span>
            )}
          </span>
          {name}
          <span className="sr-only"> ({STATE_NAMES[state]})</span>
        </li>
      ))}
    </ol>
  );
}
