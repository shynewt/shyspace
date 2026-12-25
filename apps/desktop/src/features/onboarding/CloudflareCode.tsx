import { ArrowRight, ExternalLink as ExternalLinkIcon, TriangleAlert } from "lucide-react";
import { type FormEvent, useId, useState } from "react";
import type { CloudflarePlace } from "../../lib/api";
import { openExternal } from "../../lib/contact";
import { Button, Input, SegmentedControl, Step } from "../../ui";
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
  onCode,
}: {
  /** Whether the person went to make a code already. */
  hasOpened: boolean;
  onOpened: () => void;
  onBack: () => void;
  onCode: (code: string, place: CloudflarePlace) => void;
}) {
  const [code, setCode] = useState("");
  const [place, setPlace] = useState<CloudflarePlace>("eu");
  const isCode = CODE.test(code.trim());
  const isWrong = code.trim() !== "" && !isCode;
  const errorId = useId();
  const warningId = useId();
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (isCode) onCode(code.trim(), place);
  };
  return (
    <form onSubmit={submit} className="flex flex-col gap-6">
      <SetupHeader
        title="Set up with Cloudflare"
        subtitle={
          <>
            First time? <ExternalLink url={TURN_ON_R2_URL}>Turn on R2</ExternalLink> in your account.
          </>
        }
        backLabel="Back to the names"
        onBack={onBack}
      />
      <ol className="flex flex-col gap-6">
        <Step number={1} isDone={hasOpened} title="Create a code">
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
          <p className="mt-2.5">
            Click <Strong>Review token</Strong>, then <Strong>Create token</Strong>, and copy the code.
          </p>
        </Step>
        <Step number={2} isDone={isCode} title="Paste it here">
          <div className="mt-2 flex flex-col gap-2">
            <Input
              aria-label="Code from Cloudflare"
              aria-invalid={isWrong}
              aria-describedby={isWrong ? `${errorId} ${warningId}` : warningId}
              type="password"
              autoComplete="off"
              value={code}
              onChange={(event) => setCode(event.target.value)}
              placeholder="cfat_…"
            />
            {isWrong && (
              <p id={errorId} className="text-xs text-danger-text">
                That doesn't look right. The code starts with cfat_.
              </p>
            )}
            <p id={warningId} className="flex gap-2 text-xs leading-relaxed">
              <TriangleAlert aria-hidden size={14} className="mt-0.5 shrink-0 text-warning" />
              Keep it private: anyone with this code could take over your Cloudflare account. The code is deleted when
              setup is done.
            </p>
          </div>
        </Step>
      </ol>
      <div className="flex items-center justify-between gap-3 border-t border-line pt-4">
        <div>
          <h2 className="text-sm font-medium">Keep data in</h2>
          <p className="text-xs text-muted">Can't be changed later</p>
        </div>
        <SegmentedControl label="Keep data in" options={PLACES} value={place} onChange={setPlace} />
      </div>
      <Button type="submit" variant="primary" size="lg" disabled={!isCode} className="group">
        Create workspace
        <ArrowRight size={15} className="transition-transform group-hover:translate-x-0.5" />
      </Button>
    </form>
  );
}

function Strong({ children }: { children: string }) {
  return <strong className="font-medium text-ink">{children}</strong>;
}
