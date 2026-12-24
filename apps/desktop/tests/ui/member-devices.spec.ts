import { expect, type Page, test } from "@playwright/test";

function settingsDialog(page: Page) {
  return page.getByRole("dialog", { name: "Settings" });
}

function devicesDialog(page: Page, name: string) {
  return page.getByRole("dialog", { name: `${name}'s devices` });
}

async function openMembers(page: Page) {
  await page.keyboard.press("Control+,");
  await settingsDialog(page).getByRole("tab", { name: "Members" }).first().click();
}

/** Grace, with a phone her first device linked at 9:05; returns the phone's id. */
async function graceWithAPhone(page: Page): Promise<string> {
  return page.evaluate(() => {
    const grace = window.fake.addMember("Grace");
    return window.fake.memberDevices.link(grace, { linkedMs: new Date(2026, 11, 3, 9, 5).getTime() });
  });
}

test.beforeEach(async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("the admin removes a member's stolen first device and their phone stays", async ({ page }) => {
  await graceWithAPhone(page);
  await openMembers(page);

  await settingsDialog(page).getByRole("button", { name: "Grace's devices" }).click();
  const devices = devicesDialog(page, "Grace");
  await expect(devices.getByRole("listitem")).toHaveCount(2);
  await devices.getByRole("button", { name: "Remove First device" }).click();
  const confirm = page.getByRole("dialog", { name: 'Remove "First device"?' });
  await expect(
    confirm.getByText(
      "It stops getting messages and can't send as Grace. The next time it's online, it deletes its copy of the workspace. If it never comes online, it keeps what it had.",
    ),
  ).toBeVisible();
  await expect(confirm.getByText(/^It linked: Device linked .*9:05/)).toBeVisible();
  await expect(confirm.getByText("The devices it linked keep working unless you remove them too.")).toBeVisible();
  // Its links are all the rest, and removing every device is removing Grace.
  await expect(confirm.getByRole("button", { name: "Also remove the devices it linked" })).toHaveCount(0);
  await confirm.getByRole("button", { name: "Remove this one" }).click();

  await expect(confirm).toBeHidden();
  await expect(devices.getByRole("listitem")).toHaveCount(1);
  await expect(devices.getByRole("listitem")).toContainText(/Device linked .*9:05/);
  await expect(devices.getByText("To remove their last device, remove them from the workspace.")).toBeVisible();
  await expect(devices.getByText("It knew the storage keys.")).toBeVisible();
  await devices.getByRole("button", { name: "Change the storage keys" }).click();
  await expect(devices).toBeHidden();
  await expect(settingsDialog(page).getByRole("tab", { name: /Storage/ })).toHaveAttribute("aria-selected", "true");
});

test("a member's only device isn't offered for removal on its own", async ({ page }) => {
  await page.evaluate(() => window.fake.addMember("Grace"));
  await openMembers(page);

  await settingsDialog(page).getByRole("button", { name: "Grace's devices" }).click();

  const devices = devicesDialog(page, "Grace");
  await expect(devices.getByRole("listitem")).toHaveCount(1);
  await expect(devices.getByText("To remove their last device, remove them from the workspace.")).toBeVisible();
  await expect(devices.getByRole("button", { name: /^Remove / })).toHaveCount(0);
});

test("removing a device with the devices it linked takes them all", async ({ page }) => {
  await page.evaluate(() => {
    const grace = window.fake.addMember("Grace");
    const phone = window.fake.memberDevices.link(grace, { linkedMs: new Date(2026, 11, 3, 9, 5).getTime() });
    window.fake.memberDevices.link(grace, { linkedMs: new Date(2026, 11, 3, 10, 30).getTime(), linkedBy: phone });
  });
  await openMembers(page);
  await settingsDialog(page).getByRole("button", { name: "Grace's devices" }).click();
  const devices = devicesDialog(page, "Grace");
  await expect(devices.getByRole("listitem")).toHaveCount(3);

  await devices.getByRole("button", { name: /^Remove Device linked .*9:05/ }).click();
  const confirm = page.getByRole("dialog", { name: /^Remove "Device linked .*9:05/ });
  await expect(confirm.getByText(/^It linked: Device linked .*10:30/)).toBeVisible();
  await expect(confirm.getByText("The devices it linked keep working unless you remove them too.")).toHaveCount(0);
  await confirm.getByRole("button", { name: "Also remove the devices it linked" }).click();

  await expect(confirm).toBeHidden();
  await expect(devices.getByRole("listitem")).toHaveCount(1);
  await expect(devices.getByRole("listitem")).toContainText("First device");
});

test("only other members have a devices button", async ({ page }) => {
  await page.evaluate(() => window.fake.addMember("Grace"));
  await openMembers(page);

  const members = settingsDialog(page).getByRole("list", { name: "Members" });
  await expect(members.getByRole("button", { name: "Grace's devices" })).toBeVisible();
  const rows = await members.getByRole("listitem").count();
  await expect(members.getByRole("button", { name: /'s devices$/ })).toHaveCount(rows - 1);
});
