import { CloudCog, ListChecks } from "lucide-react";
import { useRef } from "react";
import { MAX_PROFILE_NAME_CHARS, MAX_WORKSPACE_NAME_CHARS } from "../../lib/limits";
import { useFocusOnMount } from "../../lib/useFocusOnMount";
import { ChoiceButton, Field, Input } from "../../ui";
import type { useCreateDraft } from "./CreateForm";
import { LeftCodeNotice } from "./LeftCodeNotice";

/** The names, then the two ways to make the storage. */
export function CreateStart({
  draft,
  onCloudflare,
  onByHand,
}: {
  draft: ReturnType<typeof useCreateDraft>;
  onCloudflare: () => void;
  onByHand: () => void;
}) {
  const { workspaceName, setWorkspaceName, name, setName } = draft;
  const firstInput = useRef<HTMLInputElement>(null);
  useFocusOnMount(firstInput);
  const hasNames = workspaceName.trim() !== "" && name.trim() !== "";
  return (
    <div className="flex flex-col gap-3">
      <div className="grid grid-cols-2 gap-3">
        <Field label="Workspace">
          {(id) => (
            <Input
              id={id}
              ref={firstInput}
              value={workspaceName}
              maxLength={MAX_WORKSPACE_NAME_CHARS}
              onChange={(event) => setWorkspaceName(event.target.value)}
              placeholder="Acme"
            />
          )}
        </Field>
        <Field label="Your name">
          {(id) => (
            <Input
              id={id}
              value={name}
              maxLength={MAX_PROFILE_NAME_CHARS}
              onChange={(event) => setName(event.target.value)}
              placeholder="Ada Lovelace"
            />
          )}
        </Field>
      </div>
      <div className="mt-2">
        <h2 className="font-semibold">Storage</h2>
        <p className="mt-0.5 text-sm leading-relaxed text-muted">
          Your messages and files are kept in your own Cloudflare account. They're encrypted, so Cloudflare can't read
          them.
        </p>
      </div>
      {draft.mayHaveLeftCode && <LeftCodeNotice />}
      <ChoiceButton
        icon={<CloudCog size={18} />}
        badge="1 minute"
        detail="Copy one code from Cloudflare and paste it here."
        disabled={!hasNames}
        onClick={onCloudflare}
      >
        Set it up for me
      </ChoiceButton>
      <ChoiceButton
        icon={<ListChecks size={18} />}
        badge="15 minutes"
        detail="Make the storage and keys by hand, so shyspace never gets into your Cloudflare account. You can also use another provider."
        disabled={!hasNames}
        onClick={onByHand}
      >
        I'll do it myself
      </ChoiceButton>
      {!hasNames && <p className="text-center text-xs text-muted">Fill in both names first.</p>}
    </div>
  );
}
