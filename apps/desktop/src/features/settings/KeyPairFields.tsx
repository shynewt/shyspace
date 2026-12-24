import type { StorageKey } from "../../lib/api";
import { BUCKET_LIMITS } from "../../lib/limits";
import { Field, FieldGroup, Input } from "../../ui";

export const EMPTY_KEY: StorageKey = { access_key_id: "", secret_access_key: "" };

export function isKeyComplete(key: StorageKey): boolean {
  return key.access_key_id.trim() !== "" && key.secret_access_key.trim() !== "";
}

export function isKeyEmpty(key: StorageKey): boolean {
  return key.access_key_id.trim() === "" && key.secret_access_key.trim() === "";
}

/** What a storage key's two parts are called: close to every provider's own words. */
export const ACCESS_KEY_ID = "Access key ID";
export const SECRET_ACCESS_KEY = "Secret access key";

/** The two keys of a bucket where each device has its own access: what each is called, may do and is for. */
export const MAIN_KEY = { label: "Main key", hint: "Object Read & Write. Stays on your own devices." };
export const MEMBERS_KEY = { label: "Members' key", hint: "Object Read only. Everyone who joins gets it." };

/** One storage key, as its ID and secret, pasted from the provider. */
export function KeyPairFields({
  label,
  hint,
  value,
  onChange,
}: {
  label: string;
  hint: string;
  value: StorageKey;
  onChange: (key: StorageKey) => void;
}) {
  return (
    <FieldGroup label={label} hint={hint}>
      <Field label={ACCESS_KEY_ID}>
        {(id) => (
          <Input
            id={id}
            value={value.access_key_id}
            maxLength={BUCKET_LIMITS.access_key_id}
            onChange={(event) => onChange({ ...value, access_key_id: event.target.value })}
          />
        )}
      </Field>
      <Field label={SECRET_ACCESS_KEY}>
        {(id) => (
          <Input
            id={id}
            type="password"
            value={value.secret_access_key}
            onChange={(event) => onChange({ ...value, secret_access_key: event.target.value })}
          />
        )}
      </Field>
    </FieldGroup>
  );
}
