/** Cloudflare fills in the account the person is signed in to. */
const DASHBOARD = "https://dash.cloudflare.com/?to=/:account";

/** Everything a setup needs: making the bucket, and making its keys. */
const PERMISSIONS = [
  { key: "workers_r2", type: "edit" },
  { key: "account_api_tokens", type: "edit" },
];

export const CLOUDFLARE_CODES_URL = `${DASHBOARD}/api-tokens`;
export const TURN_ON_R2_URL = `${DASHBOARD}/r2/overview`;
/** The page to make the code on, already filled in. It can't fill in when the code ends. */
export const NEW_CODE_URL = `${CLOUDFLARE_CODES_URL}&permissionGroupKeys=${encodeURIComponent(
  JSON.stringify(PERMISSIONS),
)}&name=${encodeURIComponent("shyspace setup")}`;
