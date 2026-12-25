import { ChevronRight } from "lucide-react";
import { Fragment } from "react";

/** Where to click, in order, to reach something in the app ("Settings", "Devices", "Link a device"). */
export function MenuPath({ places }: { places: string[] }) {
  return (
    <p className="flex flex-wrap items-center gap-1.5 text-sm">
      {places.map((place, index) => (
        <Fragment key={place}>
          {index > 0 && (
            <>
              <ChevronRight size={14} aria-hidden className="shrink-0 text-decorative" />
              <span className="sr-only">, then </span>
            </>
          )}
          <span className="rounded-md border border-line bg-bg px-2 py-0.5 font-medium whitespace-nowrap text-ink">
            {place}
          </span>
        </Fragment>
      ))}
    </p>
  );
}
