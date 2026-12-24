import { useState } from "react";
import { api } from "../../lib/api";
import { showToast } from "../../lib/toast";
import { Step } from "../../ui";
import { EMPTY_KEY, isKeyComplete, isKeyEmpty, KeyPairFields, MAIN_KEY, MEMBERS_KEY } from "./KeyPairFields";
import { KeysDialog } from "./KeysDialog";
import { HowToMakeKey, HowToMakeMembersKey } from "./providerKeys";

/** Puts a new key in place of one of the two, where each device has its own access. */
export function ReplaceKeyDialog({
  kind,
  region,
  onClose,
}: {
  kind: "main" | "reading";
  region: string;
  onClose: () => void;
}) {
  const [key, setKey] = useState(EMPTY_KEY);
  const words = kind === "main" ? MAIN_KEY : MEMBERS_KEY;
  const save = async () => {
    if (kind === "main") {
      await api.replaceMainKey(key);
      showToast("The new main key works.");
      return;
    }
    await api.updateStorage(region, key.access_key_id, key.secret_access_key);
    showToast("The new members' key works.");
  };
  return (
    <KeysDialog
      title={kind === "main" ? "Replace the main key" : "Replace the members' key"}
      saveLabel="Check key and save"
      isComplete={isKeyComplete(key)}
      isEmpty={isKeyEmpty(key)}
      save={save}
      changesKit={kind === "reading"}
      onClose={onClose}
    >
      <ol className="flex flex-col gap-4">
        <Step number={1} isDone={false} title="Make a new key at Cloudflare">
          {kind === "main" ? <HowToMakeKey provider="r2" /> : <HowToMakeMembersKey />}
        </Step>
        <Step number={2} isDone={false} title="Paste it here">
          <div className="mt-2">
            <KeyPairFields {...words} value={key} onChange={setKey} />
          </div>
        </Step>
      </ol>
    </KeysDialog>
  );
}
