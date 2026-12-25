import type { ReactNode } from "react";
import type { StorageProvider } from "../../lib/api";
import { openExternal } from "../../lib/contact";

type ProviderKeys = {
  name: string;
  create: ReactNode;
  /** `which` is "this key", or "these keys". */
  remove: (which: string) => ReactNode;
};

/** Opens Cloudflare's own page of keys, in whichever account the person is signed in to. */
const CLOUDFLARE_TOKENS_URL = "https://dash.cloudflare.com/?to=/:account/r2/api-tokens";

const OPEN_CLOUDFLARE = (
  <>
    On <ExternalLink url={CLOUDFLARE_TOKENS_URL}>Cloudflare's API tokens page</ExternalLink>, choose Create Account API
    token
  </>
);

/** Where each provider makes and deletes keys. Scaleway's menus weren't verified, so its steps stay general. */
const PROVIDER_KEYS: Record<StorageProvider, ProviderKeys> = {
  scaleway: {
    name: "Scaleway",
    create: "In the Scaleway console, create a new API key for the app's IAM application, with access to this bucket.",
    remove: (which) => `In the Scaleway console, delete ${which}.`,
  },
  r2: {
    name: "Cloudflare",
    create: (
      <>
        {OPEN_CLOUDFLARE}. Give it <Strong>Object Read & Write</Strong> for this bucket only, and a name that tells it
        from the old one.
      </>
    ),
    remove: (which) => (
      <>
        On <ExternalLink url={CLOUDFLARE_TOKENS_URL}>Cloudflare's API tokens page</ExternalLink>, delete {which}. The
        page lists keys by name, so make sure it isn't one you just made.
      </>
    ),
  },
  b2: {
    name: "Backblaze",
    create: (
      <>
        With Backblaze's b2 command-line tool, run: b2 key create --bucket &lt;bucket&gt; &lt;key name&gt;
        listBuckets,listFiles,readFiles,writeFiles. The web console can only make keys that may delete old versions.{" "}
        <ExternalLink url="https://www.backblaze.com/docs/cloud-storage-create-and-manage-app-keys">
          Backblaze's guide
        </ExternalLink>
      </>
    ),
    remove: (which) => `In Application Keys, use Delete Key on ${which}.`,
  },
  s3: {
    name: "AWS",
    create: (
      <>
        In AWS: IAM › Users › the app's user › Security credentials › Create access key.{" "}
        <ExternalLink url="https://docs.aws.amazon.com/IAM/latest/UserGuide/id-credentials-access-keys-update.html">
          AWS's guide
        </ExternalLink>
      </>
    ),
    remove: (which) => `For ${which}: Actions › Deactivate, then Delete.`,
  },
  other: {
    name: "your storage provider",
    create: "At your storage provider, create a new key that can read and write this bucket, and nothing else.",
    remove: (which) => `At your storage provider, delete ${which}.`,
  },
};

export function providerName(provider: StorageProvider): string {
  return PROVIDER_KEYS[provider].name;
}

/** How to make a key that reads and writes the bucket: a shared one, or a main key. */
export function HowToMakeKey({ provider }: { provider: StorageProvider }) {
  return <p>{PROVIDER_KEYS[provider].create}</p>;
}

/** How to make the key members get where each device has its own access, which is only at Cloudflare. */
export function HowToMakeMembersKey() {
  return (
    <p>
      {OPEN_CLOUDFLARE}. Give it <Strong>Object Read only</Strong> for this bucket only, and a name that tells it from
      the old one.
    </p>
  );
}

/** How to make both keys of a bucket at Cloudflare. */
export function HowToMakeBothKeys({ bucket }: { bucket: string }) {
  return (
    <p>
      {OPEN_CLOUDFLARE}. Make one called “shyspace main” with <Strong>Object Read & Write</Strong>, and one called
      “shyspace members” with <Strong>Object Read only</Strong>, both for{" "}
      {bucket ? <Strong>{bucket}</Strong> : "this bucket"} only.
    </p>
  );
}

export function HowToDeleteOldKeys({ provider, count }: { provider: StorageProvider; count: number }) {
  return <p>{PROVIDER_KEYS[provider].remove(count > 1 ? "these keys" : "this key")}</p>;
}

function Strong({ children }: { children: ReactNode }) {
  return <strong className="font-medium text-ink">{children}</strong>;
}

export function ExternalLink({ url, children }: { url: string; children: ReactNode }) {
  return (
    <a
      href={url}
      onClick={(event) => {
        event.preventDefault();
        openExternal(url);
      }}
      className="text-accent-text underline-offset-2 hover:underline"
    >
      {children}
    </a>
  );
}
