import { CircleAlert, CircleCheck, Lock, PlugZap, Sparkles } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { type FormEvent, useRef, useState } from "react";
import { api, type BucketConfig, type Session, type StorageKey } from "../../lib/api";
import { BUCKET_LIMITS, MAX_PROFILE_NAME_CHARS, MAX_WORKSPACE_NAME_CHARS } from "../../lib/limits";
import { CLOUDFLARE_R2, describeProvider, hasPath, parseStorageEndpoint } from "../../lib/storageEndpoint";
import { reportError } from "../../lib/toast";
import { useFocusOnMount } from "../../lib/useFocusOnMount";
import { Button, Field, Input, rise } from "../../ui";
import {
  ACCESS_KEY_ID,
  EMPTY_KEY,
  isKeyComplete,
  KeyPairFields,
  MAIN_KEY,
  MEMBERS_KEY,
  SECRET_ACCESS_KEY,
} from "../settings/KeyPairFields";
import { HowToMakeBothKeys } from "../settings/providerKeys";
import { SubmitButton } from "./SubmitButton";

const EMPTY_BUCKET: BucketConfig = {
  endpoint: "",
  region: "us-east-1",
  bucket: "",
  access_key_id: "",
  secret_access_key: "",
};

/** The local test bucket from docs/development.md, filled in for debug builds only. */
const LOCAL_BUCKET: BucketConfig = {
  endpoint: "http://localhost:9000",
  region: "us-east-1",
  bucket: "shyspace",
  access_key_id: "shyadmin",
  secret_access_key: "shysecret123",
};

const STARTING_BUCKET = import.meta.env.TAURI_ENV_DEBUG === "true" ? LOCAL_BUCKET : EMPTY_BUCKET;

/** What's typed in the form, kept by whoever shows it, so a look at another way to start loses nothing. */
export function useCreateDraft() {
  const [workspaceName, setWorkspaceName] = useState("");
  const [name, setName] = useState("");
  /** Its key is the one everybody shares, or the main key where each device has its own access. */
  const [bucket, setBucket] = useState(STARTING_BUCKET);
  const [membersKey, setMembersKey] = useState(EMPTY_KEY);
  /** The fields the person typed in themselves; a recognised address never overwrites those. */
  const typed = useRef(new Set<keyof BucketConfig>());
  return { workspaceName, setWorkspaceName, name, setName, bucket, setBucket, membersKey, setMembersKey, typed };
}

export function CreateForm({
  draft,
  onReady,
}: {
  draft: ReturnType<typeof useCreateDraft>;
  onReady: (session: Session) => void;
}) {
  const { workspaceName, setWorkspaceName, name, setName, bucket, setBucket, membersKey, setMembersKey, typed } = draft;
  const [isBusy, setBusy] = useState(false);
  const firstInput = useRef<HTMLInputElement>(null);
  useFocusOnMount(firstInput);
  const setField = (field: keyof BucketConfig) => (value: string) => {
    typed.current.add(field);
    setBucket((previous) => ({ ...previous, [field]: value }));
  };
  const recognised = parseStorageEndpoint(bucket.endpoint);
  const setEndpoint = (value: string) => {
    const parsed = parseStorageEndpoint(value);
    const isFree = (field: keyof BucketConfig, current: string) => !typed.current.has(field) || current.trim() === "";
    setBucket((previous) => ({
      ...previous,
      // A bucket's own address is the provider's endpoint plus the bucket. One after a slash may still be half typed.
      endpoint: parsed?.bucket && !hasPath(value) ? parsed.endpoint : value,
      bucket: parsed?.bucket && isFree("bucket", previous.bucket) ? parsed.bucket : previous.bucket,
      region: parsed && isFree("region", previous.region) ? parsed.region : previous.region,
    }));
  };
  const leaveOnlyEndpoint = () => {
    if (recognised?.bucket) setBucket((previous) => ({ ...previous, endpoint: recognised.endpoint }));
  };
  const reading = recognised?.provider === CLOUDFLARE_R2 ? membersKey : null;
  const isBucketComplete =
    Object.values(bucket).every((value) => value.trim() !== "") && (reading === null || isKeyComplete(reading));
  const isComplete = workspaceName.trim() !== "" && name.trim() !== "" && isBucketComplete;
  const [check, setCheck] = useState<BucketCheck>({ kind: "untested" });
  // A passed check only counts for the exact settings that were tested.
  const settingsKey = JSON.stringify([bucket, reading]);
  const isBucketVerified = check.kind === "passed" && check.settingsKey === settingsKey;

  const testBucket = async () => {
    setCheck({ kind: "testing" });
    try {
      await api.testBucket(bucket, reading);
      setCheck({ kind: "passed", settingsKey });
    } catch (error) {
      setCheck({ kind: "failed", message: String(error) });
    }
  };

  const submit = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    try {
      onReady(await api.createWorkspace(workspaceName, name, bucket, reading));
    } catch (error) {
      reportError(error);
      setBusy(false);
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-3">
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
      <div className="mt-2 flex items-center gap-2 text-xs font-medium tracking-wide text-muted uppercase">
        <Lock size={13} /> Storage bucket
      </div>
      <p className="-mt-1 text-sm leading-relaxed text-muted">
        It only ever stores encrypted data, and is the mailbox while teammates are offline. We recommend Cloudflare R2,
        where each device gets its own access. Any other S3-compatible bucket works too.
      </p>
      <BucketField
        label="Endpoint"
        value={bucket.endpoint}
        maxLength={BUCKET_LIMITS.endpoint}
        onChange={setEndpoint}
        onBlur={leaveOnlyEndpoint}
        placeholder="https://s3.eu-west-1.amazonaws.com"
        hint={recognised ? describeProvider(recognised) : "Or paste your bucket's address"}
      />
      <div className="grid grid-cols-2 gap-3">
        <BucketField
          label="Bucket"
          value={bucket.bucket}
          maxLength={BUCKET_LIMITS.bucket}
          onChange={setField("bucket")}
          placeholder="team-space"
        />
        <BucketField
          label="Region"
          value={bucket.region}
          maxLength={BUCKET_LIMITS.region}
          onChange={setField("region")}
        />
      </div>
      {reading === null ? (
        <div className="grid grid-cols-2 gap-3">
          <BucketField
            label={ACCESS_KEY_ID}
            value={bucket.access_key_id}
            maxLength={BUCKET_LIMITS.access_key_id}
            onChange={setField("access_key_id")}
          />
          <BucketField
            label={SECRET_ACCESS_KEY}
            value={bucket.secret_access_key}
            onChange={setField("secret_access_key")}
            type="password"
          />
        </div>
      ) : (
        <TwoKeys
          bucketName={bucket.bucket.trim()}
          main={bucket}
          onMainChange={(key) => setBucket((previous) => ({ ...previous, ...key }))}
          members={membersKey}
          onMembersChange={setMembersKey}
        />
      )}
      <BucketTest check={check} isVerified={isBucketVerified} canTest={isBucketComplete} onTest={testBucket} />
      <SubmitButton isBusy={isBusy} isDisabled={!isComplete || !isBucketVerified} icon={<Sparkles size={15} />}>
        {isBusy ? "Creating your workspace…" : "Create workspace"}
      </SubmitButton>
    </form>
  );
}

/** The keys of a bucket where each device gets its own access: one that gives it, one that only reads. */
function TwoKeys({
  bucketName,
  main,
  onMainChange,
  members,
  onMembersChange,
}: {
  bucketName: string;
  main: StorageKey;
  onMainChange: (key: StorageKey) => void;
  members: StorageKey;
  onMembersChange: (key: StorageKey) => void;
}) {
  const { access_key_id, secret_access_key } = main;
  return (
    <div className="flex flex-col gap-4">
      <div className="text-sm leading-relaxed text-muted">
        <HowToMakeBothKeys bucket={bucketName} />
      </div>
      <KeyPairFields {...MAIN_KEY} value={{ access_key_id, secret_access_key }} onChange={onMainChange} />
      <KeyPairFields {...MEMBERS_KEY} value={members} onChange={onMembersChange} />
    </div>
  );
}

type BucketCheck =
  | { kind: "untested" }
  | { kind: "testing" }
  | { kind: "passed"; settingsKey: string }
  | { kind: "failed"; message: string };

/** Creating is only possible once the bucket answered a write, read and delete. */
function BucketTest({
  check,
  isVerified,
  canTest,
  onTest,
}: {
  check: BucketCheck;
  isVerified: boolean;
  canTest: boolean;
  onTest: () => void;
}) {
  return (
    <div className="flex flex-col gap-2 rounded-lg border border-line bg-bg p-2.5">
      <div className="flex items-center gap-2">
        <Button
          size="sm"
          icon={<PlugZap size={13} />}
          isLoading={check.kind === "testing"}
          disabled={!canTest}
          onClick={onTest}
        >
          Test connection
        </Button>
        <AnimatePresence mode="wait" initial={false}>
          {isVerified ? (
            <motion.span key="ok" {...rise} className="flex items-center gap-1 text-sm text-success-text">
              <CircleCheck size={14} /> The bucket works
            </motion.span>
          ) : (
            <motion.span key="hint" {...rise} className="text-xs text-muted">
              {check.kind === "passed" ? "Settings changed; test again." : "Required before creating."}
            </motion.span>
          )}
        </AnimatePresence>
      </div>
      {check.kind === "failed" && (
        <p className="selectable flex gap-1.5 text-xs leading-relaxed text-danger-text">
          <CircleAlert size={14} className="mt-0.5 shrink-0" />
          {check.message}
        </p>
      )}
    </div>
  );
}

function BucketField({
  label,
  value,
  maxLength,
  onChange,
  onBlur,
  placeholder,
  hint,
  type = "text",
}: {
  label: string;
  value: string;
  maxLength?: number;
  onChange: (value: string) => void;
  onBlur?: () => void;
  placeholder?: string;
  hint?: string;
  type?: "text" | "password";
}) {
  return (
    <Field label={label} hint={hint}>
      {(id, description) => (
        <Input
          id={id}
          {...description}
          type={type}
          value={value}
          maxLength={maxLength}
          onChange={(event) => onChange(event.target.value)}
          onBlur={onBlur}
          placeholder={placeholder}
        />
      )}
    </Field>
  );
}
