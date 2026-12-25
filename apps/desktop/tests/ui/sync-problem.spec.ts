import { expect, type Page, test } from "@playwright/test";
import { answerWith, failWith } from "./support";

const LASTING = "New messages may not arrive until this is fixed.";
const REASON = "can't reach the workspace's storage: Connection refused";
const MINUTE = 60_000;
const FAILED_AT = Date.UTC(2026, 11, 25, 12);

/** Passes have failed for `minutes`, the latest at `failedAt`. */
function failing(minutes: number, failedAt = FAILED_AT) {
  return {
    peers: 0,
    last_sync_ms: failedAt - 60 * MINUTE,
    error: REASON,
    failing_since_ms: failedAt - minutes * MINUTE,
    last_failed_ms: failedAt,
    removed: false,
    likely_removed: false,
    locked: false,
    needs_update: false,
    needs_update_from: [],
    signed_as_this_device: false,
    is_only_this_device_removed: false,
    is_to_be_erased: false,
    waiting_for_pass: false,
  };
}

const working = { ...failing(0), error: null, failing_since_ms: null, last_failed_ms: null };

const report = (page: Page, status: object) => answerWith(page, "status", status, { kind: "sync" });
const card = (page: Page) => page.getByRole("region", { name: "Sync problem" });
const pill = (page: Page) => page.getByRole("group", { name: "Sync problem" });

test.beforeEach(async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("a short sync problem stays quiet, and one lasting two minutes shows a card until syncing works", async ({
  page,
}) => {
  await report(page, failing(1));
  await expect(page.getByText("Sync problem")).toBeVisible();
  await expect(card(page)).toHaveCount(0);

  await report(page, failing(2));
  await expect(card(page)).toContainText(LASTING);
  await expect(card(page)).toContainText(REASON);

  await report(page, working);
  await expect(card(page)).toHaveCount(0);
});

test("Try again waits until the next pass ends", async ({ page }) => {
  await report(page, failing(2));

  await card(page).getByRole("button", { name: "Try again" }).click();
  await expect(card(page).getByRole("button", { name: "Trying…" })).toBeDisabled();

  await report(page, failing(3, FAILED_AT + MINUTE));
  await expect(card(page).getByRole("button", { name: "Try again" })).toBeEnabled();
});

test("when trying again can't work, the card says why", async ({ page }) => {
  await report(page, failing(2));
  await failWith(page, "try_syncing_again", "couldn't go online: no network");

  await card(page).getByRole("button", { name: "Try again" }).click();

  await expect(card(page)).toContainText("couldn't go online: no network");
  await expect(card(page).getByRole("button", { name: "Try again" })).toBeEnabled();
});

test("with the sidebar hidden the problem shows in the header", async ({ page }) => {
  await page.getByRole("button", { name: "Hide sidebar" }).click();
  await report(page, failing(1));
  await expect(pill(page)).toHaveCount(0);

  await report(page, failing(2));
  await pill(page).getByText("Sync problem", { exact: true }).hover();
  await expect(page.getByRole("tooltip", { name: REASON })).toBeVisible();
  await pill(page).getByRole("button", { name: "Try again" }).click();
  await expect(pill(page).getByRole("button", { name: "Trying…" })).toBeDisabled();
});

test("after a removal nothing asks to try again", async ({ page }) => {
  await report(page, { ...failing(5), removed: true });

  await expect(page.getByText("Removed", { exact: true })).toBeVisible();
  await expect(card(page)).toHaveCount(0);
});
