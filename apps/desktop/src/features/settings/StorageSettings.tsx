import { useState } from "react";
import { api, type StorageSettings as Settings } from "../../lib/api";
import { BUCKET_LIMITS } from "../../lib/limits";
import { describeProvider, parseStorageEndpoint } from "../../lib/storageEndpoint";
import { showToast } from "../../lib/toast";
import { useFormAction } from "../../lib/useFormAction";
import { useLive } from "../../lib/useLive";
import { useWorkspace } from "../../lib/workspace";
import { Button, Field, FormError, Input } from "../../ui";
import { DeviceAccess } from "./DeviceAccess";
import { ACCESS_KEY_ID, SECRET_ACCESS_KEY } from "./KeyPairFields";
import { KeyRotation } from "./KeyRotation";
import { keyTask, useStoragePasses, useStorageRotation } from "./keyTask";
import { ManagedByAdmin } from "./layout";
import { fetchNewKit, type NewKit, NewKitDialog } from "./NewKitDialog";
import { ReplaceKeyDialog } from "./ReplaceKeyDialog";
import { StorageProtection } from "./StorageProtection";

export function StorageSettings() {
  const { session } = useWorkspace();
  return (
    <div className="flex flex-col gap-6">
      {session.is_admin ? (
        <AdminStorage />
      ) : (
        <>
          <StorageProtection />
          <ManagedByAdmin>
            Everything is stored encrypted in a bucket the admin chose. The bucket can't read any of it.
          </ManagedByAdmin>
        </>
      )}
    </div>
  );
}

/** What there is to do first, then how the bucket stands, then its settings. */
function AdminStorage() {
  const settings = useLive(api.storageSettings, (change) => change.kind === "storage");
  const passes = useStoragePasses();
  const rotation = useStorageRotation();
  const [sharedKeyTitle, setSharedKeyTitle] = useState<HTMLHeadingElement | null>(null);
  if (!settings) return <StorageProtection />;
  const task = passes && rotation ? keyTask(rotation, passes) : null;
  return (
    <>
      {task && rotation && passes && (
        <KeyRotation
          task={task}
          rotation={rotation}
          passes={passes}
          settings={settings}
          sharedKeyTitleRef={setSharedKeyTitle}
        />
      )}
      {passes && rotation !== undefined && (
        <DeviceAccess
          passes={passes}
          task={task}
          isSharedKeyAtRisk={rotation?.has_new_key === false}
          bucket={settings.bucket}
        />
      )}
      <StorageProtection />
      <section aria-label="Bucket" className="flex flex-col gap-3">
        <BucketPlace settings={settings} />
        {passes?.stage === "off" && <BucketForm settings={settings} nextStep={sharedKeyTitle} />}
        {passes?.stage === "on" && <BucketKeys settings={settings} mainKeyId={passes.main_key_id} />}
      </section>
    </>
  );
}

function BucketPlace({ settings }: { settings: Settings }) {
  const provider = parseStorageEndpoint(settings.endpoint);
  return (
    <>
      <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1 rounded-xl border border-line bg-bg px-3.5 py-2.5 text-sm">
        <dt className="text-muted">Endpoint</dt>
        <dd className="selectable truncate">
          {settings.endpoint}
          {provider && <span className="text-muted"> · {describeProvider(provider)}</span>}
        </dd>
        <dt className="text-muted">Bucket</dt>
        <dd className="selectable truncate">{settings.bucket}</dd>
      </dl>
      <p className="text-xs leading-relaxed text-muted">
        The endpoint and bucket stay fixed: the workspace's data lives there.
      </p>
    </>
  );
}

/** The keys in use where each device has its own access. */
function BucketKeys({ settings, mainKeyId }: { settings: Settings; mainKeyId: string | null }) {
  const [replacing, setReplacing] = useState<"main" | "reading" | null>(null);
  return (
    <>
      <ul aria-label="Storage keys" className="flex flex-col gap-2 text-sm">
        <KeyRow label="Main key" where="On your own devices" id={mainKeyId} onReplace={() => setReplacing("main")} />
        <KeyRow
          label="Members' key"
          where="Everyone has it; it can only read"
          id={settings.access_key_id}
          onReplace={() => setReplacing("reading")}
        />
      </ul>
      {replacing && <ReplaceKeyDialog kind={replacing} region={settings.region} onClose={() => setReplacing(null)} />}
    </>
  );
}

function KeyRow({
  label,
  where,
  id,
  onReplace,
}: {
  label: string;
  where: string;
  id: string | null;
  onReplace: () => void;
}) {
  return (
    <li className="flex items-center gap-3">
      <div className="min-w-0 flex-1">
        <p>
          <span className="font-medium">{label}</span> <span className="text-xs text-muted">{where}</span>
        </p>
        <p className="selectable truncate font-mono text-2xs text-muted">{id}</p>
      </div>
      <Button size="sm" aria-label={`Replace the ${label.toLowerCase()}`} onClick={onReplace}>
        Replace…
      </Button>
    </li>
  );
}

/** The region and the key everyone shares, which can change; the endpoint and bucket can't. */
function BucketForm({ settings, nextStep }: { settings: Settings; nextStep: HTMLElement | null }) {
  const [region, setRegion] = useState(settings.region);
  const [accessKeyId, setAccessKeyId] = useState(settings.access_key_id);
  const [secretAccessKey, setSecretAccessKey] = useState("");
  const [newKit, setNewKit] = useState<NewKit | null>(null);
  const isComplete = Boolean(region.trim() && accessKeyId.trim() && secretAccessKey.trim());
  const save = useFormAction(async () => {
    await api.updateStorage(region, accessKeyId, secretAccessKey);
    setSecretAccessKey("");
    showToast("Storage settings saved.");
    setNewKit(await fetchNewKit());
  });

  return (
    <>
      <form onSubmit={save.run} className="flex flex-col gap-3">
        <Field label="Region">
          {(id) => (
            <Input
              id={id}
              value={region}
              maxLength={BUCKET_LIMITS.region}
              onChange={(event) => setRegion(event.target.value)}
            />
          )}
        </Field>
        <Field label={ACCESS_KEY_ID}>
          {(id) => (
            <Input
              id={id}
              value={accessKeyId}
              maxLength={BUCKET_LIMITS.access_key_id}
              onChange={(event) => setAccessKeyId(event.target.value)}
            />
          )}
        </Field>
        <Field
          label={SECRET_ACCESS_KEY}
          hint="Needed to save any change. The keys are tested against the bucket first, then sent encrypted to every current member."
        >
          {(id) => (
            <Input
              id={id}
              type="password"
              value={secretAccessKey}
              onChange={(event) => setSecretAccessKey(event.target.value)}
            />
          )}
        </Field>
        <FormError message={save.error} />
        <Button type="submit" variant="primary" isLoading={save.isBusy} disabled={!isComplete} className="self-start">
          Save storage settings
        </Button>
      </form>
      <NewKitDialog newKit={newKit} returnFocusTo={nextStep} onClose={() => setNewKit(null)} />
    </>
  );
}
