import { expect, type Page, test } from "@playwright/test";

const STOPS = [
  {
    kind: "removed",
    notice: "You were removed from this workspace",
    why: "This device was removed from the workspace",
  },
  {
    kind: "likely_removed",
    notice: "This device may have been removed",
    why: "This device may have been removed from the workspace",
  },
] as const;

async function openApp(page: Page) {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
}

/** Stops this device as the core does when it follows its removal, or when the admin's device turns it away. */
async function stop(page: Page, { kind, notice }: (typeof STOPS)[number]) {
  await page.evaluate(
    (kind) => (kind === "removed" ? window.fake.removeMeFromWorkspace() : window.fake.refuseMeAsLikelyRemoved()),
    kind,
  );
  await page.getByRole("dialog", { name: notice }).getByRole("button", { name: "Keep reading" }).click();
}

for (const stopped of STOPS) {
  test(`once ${stopped.kind.replace("_", " ")}, a device offers no message box, reactions, edits or new channels and pages, and says why`, async ({
    page,
  }) => {
    await openApp(page);
    await page.evaluate(() => {
      const grace = window.fake.addMember("Grace");
      window.fake.receiveMessage(grace, "general", "Morning all");
    });
    await page.getByLabel("Message #general").fill("a draft");

    await stop(page, stopped);

    await expect(page.getByLabel("Message #general")).toHaveCount(0);
    await expect(page.getByText(`${stopped.why}, so it can't post here.`)).toBeVisible();
    await page.getByRole("log", { name: "Messages in #general" }).getByText("Morning all").hover();
    await expect(page.getByRole("button", { name: "React", exact: true })).toHaveCount(0);
    const nav = page.getByRole("navigation", { name: "Workspace" });
    await expect(nav.getByRole("button", { name: "New channel" })).toHaveCount(0);
    await expect(nav.getByRole("button", { name: "New page" })).toHaveCount(0);
  });

  test(`once ${stopped.kind.replace("_", " ")}, an open page is read-only and says why`, async ({ page }) => {
    await openApp(page);
    await page.getByRole("button", { name: "New page" }).click();
    const title = page.getByLabel("Page title");
    await title.fill("Notes");
    await title.press("Enter");
    await page.locator(".cm-content").click();
    await page.keyboard.type("written before");

    await stop(page, stopped);

    await expect(page.getByText(`${stopped.why}, so it can't edit pages.`)).toBeVisible();
    await expect(page.getByLabel("Page title")).toHaveAttribute("readonly", "");
    await expect(page.locator(".cm-content")).toHaveAttribute("contenteditable", "false");
  });

  test(`once ${stopped.kind.replace("_", " ")}, a device offers no linking, and says why`, async ({ page }) => {
    await openApp(page);
    await stop(page, stopped);

    await page.keyboard.press("Control+,");
    const settings = page.getByRole("dialog", { name: "Settings" });
    await settings.getByRole("tab", { name: "Devices" }).click();

    await expect(settings.getByText(`${stopped.why}, so it can't link devices.`)).toBeVisible();
    await expect(settings.getByRole("button", { name: "Link a device" })).toHaveCount(0);
  });
}
