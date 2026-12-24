import { Check } from "lucide-react";
import type { ReactNode } from "react";
import { cx } from "./cx";

/** One step of a numbered list of things to do, with a check mark in place of its number once it's done. */
export function Step({
  number,
  isDone,
  title,
  children,
}: {
  number: number;
  isDone: boolean;
  title: string;
  children?: ReactNode;
}) {
  return (
    <li className="flex gap-3">
      <span
        aria-hidden
        className={cx(
          "mt-px grid size-5 shrink-0 place-items-center rounded-full text-2xs font-semibold",
          isDone ? "bg-success text-on-accent" : "bg-accent-soft text-accent-text",
        )}
      >
        {isDone ? <Check size={12} /> : number}
      </span>
      <div className="flex min-w-0 flex-1 flex-col text-sm leading-relaxed text-muted">
        <p className="font-medium text-ink">
          {title}
          {isDone && <span className="sr-only"> (done)</span>}
        </p>
        {children}
      </div>
    </li>
  );
}
