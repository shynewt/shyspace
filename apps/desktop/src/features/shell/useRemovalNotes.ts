import { useCallback, useEffect, useMemo, useState } from "react";
import { api, type Change, onEraseFailed, type RemovalNote } from "../../lib/api";
import { forgetLastViewOf } from "../../lib/lastView";
import { reportError } from "../../lib/toast";
import { useLiveEverywhere } from "../../lib/useLive";

const isWorkspacesChange = (change: Change) => change.kind === "workspaces";
const NO_NOTES: RemovalNote[] = [];
const loadNone = () => Promise.resolve(NO_NOTES);

/**
 * The workspaces deleted from this device after a removal: `notes` for all the core keeps, `unread` for those not
 * dismissed yet. What this window kept about each goes too, and a deletion that failed is reported. None are read
 * until the workspaces opened: a settings file that can't be read keeps those from opening too, and that screen says so.
 */
export function useRemovalNotes(haveWorkspacesOpened: boolean): {
  notes: RemovalNote[];
  unread: RemovalNote[];
  dismiss: (workspaceId: string) => void;
} {
  const notes = useLiveEverywhere(haveWorkspacesOpened ? api.removalNotes : loadNone, isWorkspacesChange) ?? NO_NOTES;
  // Hidden at once, whether or not the core could forget it: a notice nobody can close is worse than one shown again
  // at the next start.
  const [dismissed, setDismissed] = useState<string[]>([]);

  useEffect(() => {
    for (const note of notes) forgetLastViewOf(note.workspace_id);
    // One removed from again later has a new note to read.
    setDismissed((ids) => ids.filter((id) => notes.some((note) => note.workspace_id === id)));
  }, [notes]);

  useEffect(
    () =>
      onEraseFailed((reason) =>
        reportError(
          new Error(
            `Couldn't finish deleting a workspace this device was removed from: ${reason}. shyspace tries again when it next starts.`,
          ),
        ),
      ),
    [],
  );

  const dismiss = useCallback((workspaceId: string) => {
    setDismissed((ids) => [...ids, workspaceId]);
    api.dismissRemovalNote(workspaceId).catch(reportError);
  }, []);
  const unread = useMemo(() => notes.filter((note) => !dismissed.includes(note.workspace_id)), [notes, dismissed]);
  return { notes, unread, dismiss };
}
