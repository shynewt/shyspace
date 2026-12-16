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

for (const stopped of STOPS) {
  test(`once ${stopped.kind.replace("_", " ")}, a device offers no profile, status, channel or private-channel changes`, async ({
    page,
  }) => {
    await openApp(page);
    await page.evaluate(() => window.fake.addMember("Grace"));
    const composer = page.getByLabel("Message #general");
    await composer.fill("Mine");
    await composer.press("Enter");
    const nav = page.getByRole("navigation", { name: "Workspace" });
    const channels = nav.getByRole("region", { name: "Channels" });
    await channels.hover();
    await channels.getByRole("button", { name: "Actions for the Channels section" }).click();
    await page.getByRole("menuitem", { name: "New private channel" }).click();
    const creating = page.getByRole("dialog", { name: "New private channel" });
    await creating.getByLabel("Name").fill("plans");
    await creating.getByRole("button", { name: "Add Grace" }).click();
    await creating.getByRole("button", { name: "Create private channel" }).click();
    await expect(creating).toBeHidden();

    await stop(page, stopped);

    await page.getByRole("button", { name: "People in #plans" }).click();
    const people = page.getByRole("dialog", { name: "People in #plans" });
    await expect(people.getByText(`${stopped.why}, so it can't change who's in this channel.`)).toBeVisible();
    await expect(people.getByRole("button", { name: "Add people" })).toHaveCount(0);
    await expect(people.getByRole("button", { name: "Leave channel" })).toHaveCount(0);
    await expect(people.getByRole("button", { name: "Actions for Grace" })).toHaveCount(0);
    await page.keyboard.press("Escape");

    await channels.hover();
    await channels.getByRole("button", { name: "Actions for the Channels section" }).click();
    await expect(page.getByRole("menuitem", { name: "New section" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "New private channel" })).toHaveCount(0);
    await page.keyboard.press("Escape");

    await nav.getByRole("button", { name: /^general/ }).hover();
    await page.getByRole("button", { name: "Actions for #general" }).click();
    await expect(page.getByRole("menuitem", { name: "Notifications" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "Rename" })).toHaveCount(0);
    await expect(page.getByRole("menuitem", { name: "Delete channel" })).toHaveCount(0);
    await page.keyboard.press("Escape");
    await expect(nav.getByRole("button", { name: "New direct message" })).toHaveCount(0);
    await expect(nav.getByRole("button", { name: "Message someone privately" })).toHaveCount(0);

    await page.getByRole("button", { name: /^Ada\b/ }).click();
    await expect(page.getByRole("menuitem", { name: "Appear offline" })).toBeVisible();
    await expect(page.getByRole("menuitem", { name: "Set status" })).toHaveCount(0);
    await page.keyboard.press("Escape");

    await page.keyboard.press("Control+k");
    const palette = page.getByRole("dialog", { name: "Search" });
    await expect(palette.getByText("Mark all as read")).toBeVisible();
    await expect(palette.getByText("New page")).toHaveCount(0);
    await page.keyboard.press("Escape");

    await nav.getByRole("button", { name: /^general/ }).click();
    await page
      .getByRole("log", { name: "Messages in #general" })
      .getByRole("button", { name: "Ada", exact: true })
      .click();
    const ownCard = page.getByRole("dialog", { name: "Ada's profile" });
    await expect(ownCard.getByRole("button", { name: "More actions" })).toBeVisible();
    await expect(ownCard.getByRole("button", { name: "Set status" })).toHaveCount(0);
    await expect(ownCard.getByRole("button", { name: "Edit profile" })).toHaveCount(0);
    await page.keyboard.press("Escape");

    await page.keyboard.press("Control+,");
    const settings = page.getByRole("dialog", { name: "Settings" });
    await expect(settings.getByText(`${stopped.why}, so it can't change your profile.`)).toBeVisible();
    await expect(settings.getByLabel("Display name")).toHaveCount(0);
    await expect(settings.getByRole("button", { name: "Save profile" })).toHaveCount(0);
  });
}
