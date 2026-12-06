import { CopyButton } from "./CopyButton";

/** Read-only text with a copy button, for codes and commands. */
export function CopyField({ value, label = "Copy" }: { value: string; label?: string }) {
  return (
    <div className="relative">
      <pre className="selectable max-h-28 overflow-auto rounded-lg border border-line bg-surface p-2 pr-10 font-mono text-2xs leading-relaxed break-all whitespace-pre-wrap text-muted">
        {value}
      </pre>
      <div className="absolute top-1.5 right-1.5">
        <CopyButton value={value} label={label} className="bg-surface-2" />
      </div>
    </div>
  );
}

/**
 * A long value people copy rather than read, cut to one line beside its copy
 * button, which is how the keyboard takes it. The line stays out of the tab
 * order, so tabbing doesn't read the whole value aloud; it can still be
 * selected.
 */
export function CopyLine({ value, label, fieldLabel }: { value: string; label: string; fieldLabel: string }) {
  return (
    <div className="relative">
      <input
        readOnly
        tabIndex={-1}
        value={value}
        aria-label={fieldLabel}
        spellCheck={false}
        className="selectable h-9 w-full truncate rounded-lg border border-line bg-surface pr-10 pl-2 font-mono text-2xs text-muted outline-none focus:border-accent focus:ring-3 focus:ring-accent/15"
      />
      <div className="absolute top-1 right-1">
        <CopyButton value={value} label={label} className="bg-surface-2" />
      </div>
    </div>
  );
}
