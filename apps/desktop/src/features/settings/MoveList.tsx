import { cx } from "../../ui";
import type { PersonMoving } from "./keyMoves";

/** Who already uses a new storage key, and who doesn't yet. */
export function MoveList({
  label,
  people,
  hasFailed,
}: {
  label: string;
  people: PersonMoving[] | undefined;
  hasFailed: boolean;
}) {
  if (!people) {
    return (
      <p role="status" className="text-sm text-muted">
        {hasFailed ? "Couldn't check who has moved. The app looks again every half minute." : "Checking who has moved…"}
      </p>
    );
  }
  if (people.length === 0) return null;
  return (
    <ul aria-label={label} className="flex flex-col gap-1 text-sm">
      {people.map((person) => (
        <li key={person.id} className="flex items-center justify-between gap-3">
          <span className="truncate text-ink">{person.name}</span>
          <span
            className={cx("shrink-0 text-xs", person.moved === person.devices ? "text-success-text" : "text-faint")}
          >
            {describeMove(person)}
          </span>
        </li>
      ))}
    </ul>
  );
}

function describeMove({ moved, devices }: PersonMoving): string {
  if (moved === devices) return "Moved";
  return moved === 0 ? "Not yet" : `${moved} of ${devices} devices`;
}
