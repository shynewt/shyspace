import { ArrowRight, ExternalLink as ExternalLinkIcon } from "lucide-react";
import { type FormEvent, useState } from "react";
import type { CloudflarePlace } from "../../lib/api";
import { openExternal } from "../../lib/contact";
import { Button, Field, Input, Notice, SegmentedControl, Step } from "../../ui";
import { ExternalLink } from "../settings/providerKeys";
import { NEW_CODE_URL, TURN_ON_R2_URL } from "./cloudflarePages";
import { SetupHeader } from "./SetupHeader";

const PLACES: Array<{ value: CloudflarePlace; label: string }> = [
  { value: "eu", label: "European Union" },
  { value: "anywhere", label: "Anywhere" },
];
const CODE = /^cfat_[\w-]{16,}$/;

/** Getting the code that lets shyspace make the storage, and saying what it could do. */
export function CloudflareCode({
  hasOpened,
  onOpened,
  onBack,
  onByHand,
  onCode,
}: {
  /** Whether the person went to make a code already. */
  hasOpened: boolean;
  onOpened: () => void;
  onBack: () => void;
  onByHand: () => void;
  onCode: (code: string, place: CloudflarePlace) => void;
}) {
  const [code, setCode] = useState("");
  const [place, setPlace] = useState<CloudflarePlace>("eu");
  const isCode = CODE.test(code.trim());
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (isCode) onCode(code.trim(), place);
  };
  return (
    <form onSubmit={submit} className="flex flex-col gap-5">
      <SetupHeader
        title="Set up with Cloudflare"
        subtitle={
          <>
            You need a Cloudflare account with R2 turned on.{" "}
            <ExternalLink url={TURN_ON_R2_URL}>Turn on R2</ExternalLink>
          </>
        }
        backLabel="Back to the names"
        onBack={onBack}
      />
      <Notice tone="warning" title="Keep this code private">
        <p>Anyone who gets it could take over your Cloudflare account, including any websites you have there.</p>
        <p>
          The first thing shyspace does is make it expire in an hour. It never saves the code, and deletes it when setup
          is done.
        </p>
      </Notice>
      <ol className="flex flex-col gap-5">
        <Step number={1} isDone={hasOpened} title="Get a code from Cloudflare">
          <p>
            The page is already filled in. Click <Strong>Review token</Strong>, then <Strong>Create token</Strong>, and
            copy the code.
          </p>
          <div className="mt-2.5">
            <Button
              variant={hasOpened ? "secondary" : "primary"}
              icon={<ExternalLinkIcon size={14} />}
              onClick={() => {
                onOpened();
                openExternal(NEW_CODE_URL);
              }}
            >
              {hasOpened ? "Open Cloudflare again" : "Open Cloudflare"}
            </Button>
          </div>
        </Step>
        <Step number={2} isDone={isCode} title="Paste it here">
          <Field
            label="Code from Cloudflare"
            error={code.trim() !== "" && !isCode ? "That doesn't look right. The code starts with cfat_." : null}
          >
            {(id, description) => (
              <Input
                id={id}
                {...description}
                type="password"
                autoComplete="off"
                value={code}
                onChange={(event) => setCode(event.target.value)}
                placeholder="cfat_…"
              />
            )}
          </Field>
        </Step>
      </ol>
      <div className="flex flex-col gap-1.5 border-t border-line pt-4">
        <div className="flex items-baseline justify-between text-sm">
          <h2 className="font-medium">Where to keep your data</h2>
          <span className="text-xs text-muted">You can't change this later</span>
        </div>
        <SegmentedControl
          label="Where to keep your data"
          options={PLACES}
          value={place}
          onChange={setPlace}
          width="full"
        />
      </div>
      <div className="flex flex-col gap-2">
        <Button type="submit" variant="primary" size="lg" disabled={!isCode} className="group">
          Create workspace
          <ArrowRight size={15} className="transition-transform group-hover:translate-x-0.5" />
        </Button>
        <Button variant="ghost" onClick={onByHand}>
          Use my own S3 storage instead
        </Button>
      </div>
    </form>
  );
}

function Strong({ children }: { children: string }) {
  return <strong className="font-medium text-ink">{children}</strong>;
}
