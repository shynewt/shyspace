import { type ReactNode, type Ref, useId } from "react";

/** Something to do about the workspace's storage, in Settings › Storage. */
export function StorageCard({
  title,
  description,
  titleRef,
  children,
}: {
  title: string;
  description: string;
  /** For moving focus to the card, which also scrolls it into view. */
  titleRef?: Ref<HTMLHeadingElement>;
  children: ReactNode;
}) {
  const titleId = useId();
  return (
    <section
      aria-labelledby={titleId}
      className="flex flex-col gap-4 rounded-xl border border-line bg-surface px-4 py-3.5"
    >
      <header>
        <h4
          ref={titleRef}
          id={titleId}
          tabIndex={titleRef ? -1 : undefined}
          className="text-sm font-semibold outline-none"
        >
          {title}
        </h4>
        <p className="mt-1 text-sm leading-relaxed text-muted">{description}</p>
      </header>
      {children}
    </section>
  );
}
