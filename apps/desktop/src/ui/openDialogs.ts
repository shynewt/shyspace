import { useLayoutEffect, useRef } from "react";

type OpenDialog = { askToClose: () => void };

/** The dialogs on screen, the top one last. */
const openDialogs: OpenDialog[] = [];

/**
 * Radix hands Escape over to a dialog a moment after it's on screen; until then the one under it still gets the key and
 * would close with everything above it. The returned handler passes such a key on to the top dialog.
 */
export function useEscapeForTopDialog(open: boolean, onOpenChange: (open: boolean) => void) {
  const askToClose = useRef(() => {});
  const self = useRef<OpenDialog>({ askToClose: () => askToClose.current() });
  useLayoutEffect(() => {
    askToClose.current = () => onOpenChange(false);
  }, [onOpenChange]);
  useLayoutEffect(() => {
    if (!open) return;
    const dialog = self.current;
    openDialogs.push(dialog);
    return () => {
      openDialogs.splice(openDialogs.indexOf(dialog), 1);
    };
  }, [open]);
  return (event: KeyboardEvent) => {
    const top = openDialogs.at(-1);
    if (!top || top === self.current) return;
    event.preventDefault();
    top.askToClose();
  };
}
