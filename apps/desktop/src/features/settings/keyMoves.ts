import { useEffect, useState } from "react";
import { api, type DeviceMove, type Member, onChange } from "../../lib/api";
import { useMembers } from "../../lib/members";
import { displayName } from "../../lib/people";
import { useWorkspace } from "../../lib/workspace";

/** A person and how many of their devices use the newest storage keys. */
export type PersonMoving = { id: string; name: string; isMe: boolean; devices: number; moved: number };

/** Nothing announces a device that moved, so a list on screen looks again by itself. */
const LOOK_AGAIN_MS = 30_000;
const MAX_NAMED = 3;

/** Who uses the newest storage keys: undefined until known, and `hasFailed` while the bucket can't say. */
export function useKeyMoves(): { people: PersonMoving[] | undefined; hasFailed: boolean } {
  const { session } = useWorkspace();
  const members = useMembers();
  const [devices, setDevices] = useState<DeviceMove[]>();
  const [hasFailed, setFailed] = useState(false);
  useEffect(() => {
    let latest = 0;
    let answered = 0;
    const look = () => {
      latest += 1;
      const mine = latest;
      return api.storageMoves().then(
        (moves) => {
          // An answer overtaken by a later look may be about the keys before these.
          if (mine !== latest) return;
          answered = mine;
          setDevices(moves);
          setFailed(false);
        },
        (error) => {
          console.error(error);
          if (mine !== latest) return;
          answered = mine;
          // What was known may be about the keys before these.
          setDevices(undefined);
          setFailed(true);
        },
      );
    };
    void look();
    // Only a change of keys overtakes a look: on a slow network, none would ever get to answer otherwise.
    const timer = setInterval(() => {
      if (answered === latest) void look();
    }, LOOK_AGAIN_MS);
    const unsubscribe = onChange((change) => {
      if (change.kind === "key_rotation" || change.kind === "storage") void look();
    });
    return () => {
      latest += 1;
      clearInterval(timer);
      unsubscribe();
    };
  }, []);
  return { people: devices && byPerson(devices, members, session.me), hasFailed };
}

/** People know each other by name, not by device. */
function byPerson(devices: DeviceMove[], members: Member[] | undefined, me: string): PersonMoving[] {
  const people = new Map<string, PersonMoving>();
  for (const { member, has_moved } of devices) {
    const isMe = member === me;
    const name = displayName(members?.find((candidate) => candidate.id === member)?.name ?? "", member);
    const person = people.get(member) ?? {
      id: member,
      name: isMe ? "Your other devices" : name,
      isMe,
      devices: 0,
      moved: 0,
    };
    person.devices += 1;
    if (has_moved) person.moved += 1;
    people.set(member, person);
  }
  return [...people.values()];
}

export function stillToMove(people: PersonMoving[]): PersonMoving[] {
  return people.filter((person) => person.moved < person.devices);
}

/** "Grace and your other devices", or "5 people" once that's too long to read. */
export function inASentence(people: PersonMoving[]): string {
  if (people.length > MAX_NAMED) return `${people.length} people`;
  const names = people.map((person) => (person.isMe ? "your other devices" : person.name));
  return new Intl.ListFormat("en-GB", { type: "conjunction" }).format(names);
}
