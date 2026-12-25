import { Notice } from "../../ui";
import { ExternalLink } from "../settings/providerKeys";
import { CLOUDFLARE_CODES_URL } from "./cloudflarePages";

/** For someone who went to make a code and came back without using it. */
export function LeftCodeNotice() {
  return (
    <Notice tone="warning" title="Did you already make a code?">
      <p>
        If you don't need it, delete “shyspace setup” in Cloudflare. It won't expire by itself.{" "}
        <ExternalLink url={CLOUDFLARE_CODES_URL}>Open Cloudflare</ExternalLink>
      </p>
    </Notice>
  );
}
