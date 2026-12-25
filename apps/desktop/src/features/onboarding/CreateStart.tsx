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
          Your messages and files are kept in storage you own. They're encrypted, so the provider can't read them.
        </p>
      </div>
      {draft.mayHaveLeftCode && <LeftCodeNotice />}
      <ChoiceButton
        icon={<CloudCog size={18} />}
        badge="1 minute"
        detail="The easiest way. Copy one code from Cloudflare and paste it here."
        disabled={!hasNames}
        onClick={onCloudflare}
      >
        Set up Cloudflare for me
      </ChoiceButton>
      <ChoiceButton
        icon={<ListChecks size={18} />}
        badge="15 minutes"
        detail="Works with any S3-compatible provider: Cloudflare R2, AWS, Backblaze, Scaleway and others. You make the bucket and keys, so shyspace never gets into your account."
        disabled={!hasNames}
        onClick={onByHand}
      >
        Use my own S3 storage
      </ChoiceButton>
      {!hasNames && <p className="text-center text-xs text-muted">Fill in both names first.</p>}
    </div>
  );
}
