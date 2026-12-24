import { type ReactNode, useId } from "react";

/** Fields that make one thing together, like a key and its secret, named and explained once above them. */
export function FieldGroup({ label, hint, children }: { label: string; hint?: ReactNode; children: ReactNode }) {
  const hintId = useId();
  return (
    <fieldset aria-describedby={hint ? hintId : undefined} className="min-w-0">
      <legend className="text-sm font-medium text-ink">{label}</legend>
      {hint && (
        <p id={hintId} className="text-xs leading-relaxed text-muted">
          {hint}
        </p>
      )}
      <div className="mt-2 grid grid-cols-2 gap-3">{children}</div>
    </fieldset>
  );
}
