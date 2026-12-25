import type { InvokeArgs } from "@tauri-apps/api/core";
import { emit } from "@tauri-apps/api/event";
import type { BucketConfig, CloudflareResult, CloudflareStep, Session, StorageKey } from "../../../src/lib/api";
import { requireString } from "./helpers";

export const NOT_CLOUDFLARE = Symbol("not a Cloudflare command");

const STEPS: CloudflareStep[] = [
  "limit_code",
  "make_storage",
  "make_keys",
  "protect_messages",
  "create_workspace",
  "delete_code",
];

type Context = {
  createWorkspace: (workspaceName: string, name: string, bucket: BucketConfig, reading: StorageKey) => Session;
};

/** Setting up storage at Cloudflare: goes through its steps, failing where a test says. */
export class FakeCloudflare {
  /** The step that fails next, once, and the core's words for it. */
  failsAt: { step: CloudflareStep; message: string } | null = null;
  /** Why the next cancel fails. */
  cancelFails: string | null = null;
  canDeleteCode = true;
  /** Stops before this step until `goOn`. */
  holdsAt: CloudflareStep | null = null;
  /** What the app sent, for tests to look at. */
  place: string | null = null;
  private names: { workspace: string; mine: string } | null = null;
  private doneCount = 0;
  private release: (() => void) | null = null;

  constructor(private readonly context: Context) {}

  goOn(): void {
    this.holdsAt = null;
    this.release?.();
  }

  handle(command: string, args?: InvokeArgs): unknown {
    switch (command) {
      case "start_cloudflare_setup":
        this.names = { workspace: requireString(args, "workspaceName"), mine: requireString(args, "name") };
        this.place = requireString(args, "place");
        this.doneCount = 0;
        return this.run();
      case "continue_cloudflare_setup":
        return this.run();
      case "cancel_cloudflare_setup": {
        const failure = this.cancelFails;
        this.cancelFails = null;
        if (failure) throw failure;
        const isCodeDeleted = this.doneCount > 0;
        this.names = null;
        return isCodeDeleted;
      }
      default:
        return NOT_CLOUDFLARE;
    }
  }

  private async run(): Promise<CloudflareResult> {
    if (!this.names) throw "no Cloudflare setup is running";
    for (const [index, step] of STEPS.entries()) {
      await emit("cloudflare-step", step);
      if (this.holdsAt === step) {
        await new Promise<void>((resolve) => {
          this.release = resolve;
        });
      }
      if (this.failsAt?.step === step) {
        const { message } = this.failsAt;
        this.failsAt = null;
        throw message;
      }
      this.doneCount = Math.max(this.doneCount, index + 1);
    }
    const bucket = {
      endpoint: "https://0123abcd.eu.r2.cloudflarestorage.com",
      region: "auto",
      bucket: "shyspace-0123abcd",
      access_key_id: "MAIN",
      secret_access_key: "main-secret",
    };
    const reading = { access_key_id: "MEMBERS", secret_access_key: "members-secret" };
    const session = this.context.createWorkspace(this.names.workspace, this.names.mine, bucket, reading);
    return { session, is_code_deleted: this.canDeleteCode };
  }
}
