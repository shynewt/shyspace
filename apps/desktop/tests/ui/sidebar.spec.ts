import { expect, test } from "@playwright/test";
import { answerWith, chooseInSubmenu } from "./support";

const LONG_NAME = "customer-feedback-and-support-escalations";

test.beforeEach(async ({ page }) => {
  await page.goto("");
  await page.getByRole("navigation", { name: "Workspace" }).waitFor();
});

test("a channel's actions never cover its name", async ({ page }) => {
  await page.getByRole("button", { name: "New channel" }).click();
  await page.getByLabel("Channel name").fill(LONG_NAME);
  await page.getByLabel("Channel name").press("Enter");
  await expect(page.getByLabel(`Message #${LONG_NAME}`)).toBeVisible();

  const item = page
    .getByRole("navigation", { name: "Workspace" })
    .getByRole("button", { name: LONG_NAME, exact: true });
  await item.hover();
  const actions = page.getByRole("button", { name: `Actions for #${LONG_NAME}` });
  await expect(actions).toHaveCSS("opacity", "1");
  // The actions grow into place, so measure both at once until they settle.
  const name = item.getByText(LONG_NAME);
  await expect
    .poll(async () => {
      const [nameBox, buttonBox] = await Promise.all([name.boundingBox(), actions.boundingBox()]);
      if (!nameBox || !buttonBox) throw new Error("sidebar not laid out");
      return buttonBox.x - (nameBox.x + nameBox.width);
    })
    .toBeGreaterThanOrEqual(0);
});

test("a channel's alert level doesn't look like a mention", async ({ page }) => {
  const general = page.getByRole("button", { name: "general", exact: true });
  await general.hover();
  await page.getByRole("button", { name: "Actions for #general" }).click();
  await chooseInSubmenu(page, "Notifications", "Mentions only");

  const item = page.getByRole("button", { name: "general, mentions only" });
  await expect(item).toBeVisible();
  await expect(item.locator(".lucide-at-sign")).toHaveCount(0);
});

test("an update notice names whose app sent what this version can't read, without guessing why", async ({ page }) => {
  const [grace, alan] = await page.evaluate(() => [window.fake.addMember("Grace"), window.fake.addMember("Alan")]);
  const stuck = (from: string[]) => ({
    peers: 1,
    last_sync_ms: Date.now(),
    error: null,
    failing_since_ms: null,
    last_failed_ms: null,
    removed: false,
    likely_removed: false,
    locked: false,
    needs_update: true,
    needs_update_from: from,
    signed_as_this_device: false,
    is_only_this_device_removed: false,
    is_to_be_erased: false,
    waiting_for_pass: false,
  });
  await answerWith(page, "status", stuck([grace]), { kind: "sync" });
  await page.getByText("Update shyspace").hover();
  await expect(page.getByRole("tooltip")).toHaveText(
    "Grace's app sent something this version can't read. Updating shyspace usually fixes it; if it doesn't, ask Grace or an admin.",
  );

  await page.mouse.move(600, 400);
  await answerWith(page, "status", stuck([grace, alan]), { kind: "sync" });
  await page.getByText("Update shyspace").hover();
  await expect(page.getByRole("tooltip")).toHaveText(
    "Grace's and Alan's apps sent something this version can't read. Updating shyspace usually fixes it; if it doesn't, ask them or an admin.",
  );

  await page.mouse.move(600, 400);
  await answerWith(page, "status", stuck(["f".repeat(64)]), { kind: "sync" });
  await page.getByText("Update shyspace").hover();
  await expect(page.getByRole("tooltip")).toHaveText(
    "A teammate's app sent something this version can't read. Updating shyspace usually fixes it; if it doesn't, ask an admin.",
  );
});

test("a warning that someone signed as this device shows beside the sync status, not instead of it", async ({
  page,
}) => {
  const warned = (error: string | null) => ({
    peers: 1,
    last_sync_ms: Date.now(),
    error,
    failing_since_ms: error === null ? null : Date.now(),
    last_failed_ms: error === null ? null : Date.now(),
    removed: false,
    likely_removed: false,
    locked: false,
    needs_update: false,
    needs_update_from: [],
    signed_as_this_device: true,
    is_only_this_device_removed: false,
    is_to_be_erased: false,
    waiting_for_pass: false,
  });
  await answerWith(page, "status", warned(null), { kind: "sync" });

  await expect(page.getByText("Live · 1 peer")).toBeVisible();
  await page.getByText("Someone signed as this device").hover();
  await expect(page.getByRole("tooltip")).toHaveText(
    "Someone signed a change as this device that it never made. Messages you sent may not have arrived: check, and send again any that are missing. Membership and key changes are still safe.",
  );

  await page.mouse.move(600, 400);
  await answerWith(page, "status", warned("The bucket can't be reached."), { kind: "sync" });
  await expect(page.getByText("Sync problem")).toBeVisible();
  await expect(page.getByText("Someone signed as this device")).toBeVisible();
});

test("a device whose uploads wait for the admin's app says who gets its messages meanwhile", async ({ page }) => {
  const status = {
    peers: 1,
    last_sync_ms: Date.now(),
    error: null,
    failing_since_ms: null,
    last_failed_ms: null,
    removed: false,
    likely_removed: false,
    locked: false,
    needs_update: false,
    needs_update_from: [],
    signed_as_this_device: false,
    is_only_this_device_removed: false,
    is_to_be_erased: false,
    waiting_for_pass: true,
  };
  await answerWith(page, "status", status, { kind: "sync" });

  await expect(page.getByText("Live · 1 peer")).toBeVisible();
  await page.getByText("Waiting for the admin's app").hover();
  await expect(page.getByRole("tooltip")).toHaveText(
    "What you write reaches people who are online now. Everyone else gets it once the workspace admin's app has been open.",
  );

  await page.mouse.move(600, 400);
  await answerWith(page, "status", { ...status, waiting_for_pass: false }, { kind: "sync" });
  await expect(page.getByText("Waiting for the admin's app")).toHaveCount(0);
});

test("a workspace you were removed from but that stays here says so, rather than connecting forever", async ({
  page,
}) => {
  const removedAfterRestart = {
    peers: 0,
    last_sync_ms: null,
    error: null,
    failing_since_ms: null,
    last_failed_ms: null,
    removed: true,
    likely_removed: false,
    locked: false,
    needs_update: false,
    needs_update_from: [],
    signed_as_this_device: false,
    is_only_this_device_removed: false,
    is_to_be_erased: false,
    waiting_for_pass: false,
  };
  await answerWith(page, "status", removedAfterRestart, { kind: "sync" });

  await expect(page.getByText("Removed", { exact: true })).toBeVisible();
  await expect(page.getByText("Connecting…")).toHaveCount(0);
});

test("syncing through the bucket alone looks calm, not like a warning", async ({ page }) => {
  const idle = {
    peers: 0,
    last_sync_ms: Date.now(),
    error: null,
    failing_since_ms: null,
    last_failed_ms: null,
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
  await answerWith(page, "status", idle, { kind: "sync" });

  const label = page.getByText("Synced via bucket");
  await expect(label).toBeVisible();
  const [dot, warning] = await label.locator("xpath=preceding-sibling::span/span[last()]").evaluate((element) => {
    const probe = document.createElement("span");
    probe.style.color = "var(--warning)";
    document.body.append(probe);
    const colors = [getComputedStyle(element).backgroundColor, getComputedStyle(probe).color];
    probe.remove();
    return colors;
  });
  expect(dot).not.toBe(warning);
});

test("switching views while one fades in on a slow machine still shows the one chosen", async ({ page }) => {
  await page.getByRole("button", { name: "Inbox", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Inbox", level: 1 })).toBeVisible();

  // Frames take 60 ms, as on a busy machine, and each switch comes a frame after the last view appears.
  const shown = await page.evaluate(async () => {
    const slowFrame = () =>
      new Promise((resolve) =>
        requestAnimationFrame(() => {
          const end = performance.now() + 60;
          while (performance.now() < end) {}
          resolve(null);
        }),
      );
    const heading = () => document.querySelector("main h1")?.textContent;
    const headings: (string | null | undefined)[] = [];
    for (let round = 0; round < 12; round++) {
      for (const name of ["Later", "Inbox"]) {
        const button = [...document.querySelectorAll("nav button")].find((item) => item.textContent === name);
        if (!(button instanceof HTMLButtonElement)) throw new Error(`no ${name} button`);
        button.click();
        for (let frame = 0; frame < 40 && heading() !== name; frame++) await slowFrame();
        headings.push(heading());
        await slowFrame();
      }
    }
    return headings;
  });
  expect(shown).toEqual(Array.from({ length: 12 }, () => ["Later", "Inbox"]).flat());
});

test("a direct message shows the person's status beside their name", async ({ page }) => {
  await page.evaluate(() => {
    const grace = window.fake.addMember("Grace");
    window.fake.handle("open_dm", { members: [grace] });
    window.fake.setMemberStatus(grace, { emoji: "📅", text: "In a meeting", until_ms: null, alerts: "all" });
  });
  const dm = page
    .getByRole("navigation", { name: "Workspace" })
    .getByRole("button", { name: /^Grace, direct message/ });
  await expect(dm).toContainText("📅");
  await expect(dm).toHaveAccessibleName(/^Grace, direct message, 📅 In a meeting/);
});
