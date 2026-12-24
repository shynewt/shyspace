import { ChevronRight, RefreshCw, ShieldCheck, ShieldQuestion, TriangleAlert } from "lucide-react";
import type { ReactNode } from "react";
import { api, type ProtectionCheck } from "../../lib/api";
import { CLOUDFLARE_R2, parseStorageEndpoint } from "../../lib/storageEndpoint";
import { useFormAction } from "../../lib/useFormAction";
import { useLive } from "../../lib/useLive";
import { useWorkspace } from "../../lib/workspace";
import { Button, FormError, Notice, RelativeTime, Tooltip } from "../../ui";
import { describeKeyTask, keyTask, useStoragePasses, useStorageRotation } from "./keyTask";
import { useAdminName } from "./layout";

/** Whether the bucket keeps deleted and overwritten data, as last checked. */
export function useStorageProtection(): ProtectionCheck | undefined {
  return useLive(api.storageProtection, (change) => change.kind === "storage_protection");
}

/** What someone should act on in Storage, if anything: a key a removed member has, or a bucket that can lose data. */
function useStorageAttention(): string | null {
  const { session } = useWorkspace();
  const isUnprotected = useStorageProtection()?.state === "unprotected";
  const rotation = useStorageRotation();
  const passes = useStoragePasses();
  // Only the admin can fix either, so only the admin is asked to.
  if (!session.is_admin) return null;
  const task = rotation && passes ? keyTask(rotation, passes) : null;
  const toDo = task && rotation && describeKeyTask(task, rotation);
  if (toDo) return toDo;
  return isUnprotected ? "Storage can lose data" : null;
}

export function useStorageNeedsAttention(): boolean {
  return useStorageAttention() !== null;
}

/** A warning sign for wherever the way to Storage starts, while the bucket can lose data. */
export function StorageAttentionSign() {
  const attention = useStorageAttention();
  if (!attention) return null;
  return (
    <Tooltip label={attention}>
      <TriangleAlert
        role="img"
        aria-label={`Storage needs attention: ${attention}`}
        size={14}
        className="relative ml-auto shrink-0 text-danger"
      />
    </Tooltip>
  );
}

/** How safe the workspace's data is in the bucket, how to fix it, and a way to check again. */
export function StorageProtection() {
  const { session } = useWorkspace();
  const protection = useStorageProtection();
  const settings = useLive(api.storageSettings, (change) => change.kind === "storage");
  if (!protection || !settings) return null;
  // A device with its own access can't check, and only the admin can do anything about it.
  if (protection.state === "unknown" && !session.is_admin) return null;
  const provider = parseStorageEndpoint(settings.endpoint)?.provider ?? null;
  return (
    <section aria-label="Storage protection" className="flex flex-col gap-3">
      <ProtectionNotice protection={protection} provider={provider} />
      {protection.state !== "locked" && <ProviderSteps folder={`${settings.workspace_id}/`} provider={provider} />}
      <CheckAgain checkedMs={protection.checked_ms} />
    </section>
  );
}

function ProtectionNotice({ protection, provider }: { protection: ProtectionCheck; provider: string | null }) {
  switch (protection.state) {
    case "locked":
      return (
        <p className="flex items-center gap-2 text-sm">
          <ShieldCheck size={16} className="shrink-0 text-success" />
          <span>
            <span className="font-medium text-success-text">Protected.</span> The bucket refuses to delete the
            workspace's data.
          </span>
        </p>
      );
    case "unknown":
      return (
        <p className="flex items-center gap-2 text-sm text-muted">
          <ShieldQuestion size={16} className="shrink-0 text-decorative" />
          Couldn't check yet whether the bucket keeps deleted data.
        </p>
      );
    case "old_versions_unreadable":
      return (
        <Notice tone="warning" title="Couldn't check old versions">
          <p>
            The bucket keeps versions, but the members' key can't read old versions, so shyspace can't check that they
            hold the data. Add s3:GetObjectVersion to the key's permissions, then check again.
          </p>
          <WhoFixesIt />
        </Notice>
      );
    case "versioned":
      return (
        <Notice tone="warning" title="Partly protected">
          <p>
            Accidents can be undone. If the members' key can't delete old versions (the recommended setup below),
            nothing can be destroyed for good, but shyspace can't check that from here. Otherwise, anyone with the
            bucket keys could still delete old versions.
          </p>
          <WhoFixesIt />
        </Notice>
      );
    case "unprotected":
      return (
        <Notice tone="danger" title="Your storage can lose data">
          {provider === CLOUDFLARE_R2 ? (
            <p>
              Nothing stops your workspace's messages being deleted from the bucket, and R2 keeps no old versions to
              bring them back. Add a lock rule at Cloudflare, as below.
            </p>
          ) : (
            <p>
              Anyone with the bucket keys can delete or overwrite your workspace's data, and nothing could bring it
              back. Turn on versioning, and give members a key that can't delete old versions, as below.
            </p>
          )}
          <WhoFixesIt />
        </Notice>
      );
  }
}

function WhoFixesIt() {
  const { session } = useWorkspace();
  const adminName = useAdminName();
  if (session.is_admin) return <p className="text-muted">You can fix this at your storage provider.</p>;
  if (!adminName) return null;
  return <p className="text-muted">Ask {adminName} to fix this: only the admin manages the bucket.</p>;
}

/** Steps per provider, with the workspace's own folders (`prefix` ends in a slash). */
function providerSteps(prefix: string): { provider: string; steps: ReactNode }[] {
  const folder = (name: string) => <code>{`${prefix}${name}`}</code>;
  return [
    {
      provider: CLOUDFLARE_R2,
      steps: (
        <>
          In the bucket's Settings › Bucket lock rules, add a rule for {folder("ops/")}. Don't lock {folder("mls/")}:
          membership changes repair it by overwriting. R2 keeps no old versions, so back up {folder("files/")} another
          way.
        </>
      ),
    },
    {
      provider: "Scaleway",
      steps: (
        <>
          Turn on versioning. Give the members' key a bucket policy that allows <code>s3:GetObject</code>,{" "}
          <code>s3:GetObjectVersion</code>, <code>s3:PutObject</code>, <code>s3:DeleteObject</code> and{" "}
          <code>s3:ListBucket</code>, but not <code>s3:DeleteObjectVersion</code>. Add lifecycle rules that delete old
          versions under {folder("files/")} and {folder("recovery/")} after 30 days, and none for {folder("ops/")} or{" "}
          {folder("mls/")}.
        </>
      ),
    },
    {
      provider: "AWS S3",
      steps: (
        <>
          Turn on versioning, give the members' key <code>s3:GetObjectVersion</code> but no{" "}
          <code>s3:DeleteObjectVersion</code>, and expire old versions under {folder("files/")} after 30 days. Don't set
          an Object Lock default retention: it covers the whole bucket.
        </>
      ),
    },
    {
      provider: "MinIO",
      steps: (
        <>
          Run <code>mc version enable</code>. Give the members' policy <code>s3:GetObjectVersion</code>, and an explicit
          Deny on <code>s3:DeleteObjectVersion</code> for {folder("*")}: in MinIO, leaving it out isn't enough. MinIO's
          open-source edition is no longer maintained.
        </>
      ),
    },
  ];
}

/** The steps for `provider`, or for every one this knows when the bucket is somewhere else. */
function ProviderSteps({ folder, provider }: { folder: string; provider: string | null }) {
  const everyProvider = providerSteps(folder);
  const own = everyProvider.filter((candidate) => provider !== null && candidate.provider.startsWith(provider));
  const shown = own.length > 0 ? own : everyProvider;
  return (
    <details className="group rounded-xl border border-line px-3.5 py-2.5">
      <summary className="flex cursor-default list-none items-center gap-1.5 rounded-md text-sm font-medium [&::-webkit-details-marker]:hidden">
        <ChevronRight size={14} className="text-decorative transition-transform group-open:rotate-90" />
        How to protect your bucket
      </summary>
      <p className="mt-2.5 text-sm leading-relaxed text-muted">
        This workspace keeps everything under <code>{folder}</code> in the bucket; rules must name that folder.
      </p>
      <dl className="mt-2.5 flex flex-col gap-2 text-sm leading-relaxed">
        {shown.map(({ provider, steps }) => (
          <div key={provider}>
            <dt className="font-medium">{provider}</dt>
            <dd className="text-muted">{steps}</dd>
          </div>
        ))}
      </dl>
      <p className="mt-2.5 text-sm leading-relaxed">
        <span className="font-medium">Don't lock the whole bucket.</span>{" "}
        <span className="text-muted">
          shyspace deletes and overwrites some of its own files (deleted files, invites, the recovery snapshot, peers),
          so a whole-bucket lock breaks it.
        </span>
      </p>
    </details>
  );
}

function CheckAgain({ checkedMs }: { checkedMs: number | null }) {
  const check = useFormAction(async () => {
    await api.checkStorageProtection();
  });
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-center gap-3">
        <Button
          size="sm"
          icon={<RefreshCw size={13} />}
          isLoading={check.isBusy}
          onClick={() => check.run()}
          className="self-start"
        >
          Check again
        </Button>
        <span className="text-xs text-faint">
          {checkedMs === null ? (
            "Not checked yet"
          ) : (
            <>
              Last checked <RelativeTime ms={checkedMs} />
            </>
          )}
        </span>
      </div>
      <FormError message={check.error} />
    </div>
  );
}
