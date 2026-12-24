import { expect, type Page, test } from "@playwright/test";
import { failWith } from "./support";

declare global {
  interface Window {
    reachTheBucket?: () => void;
    answerTheFirstLook?: () => void;
  }
}

/** Settings › Storage; the tab, to see its sign, and the panel. */
async function openStorage(page: Page) {
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  const tab = settings.getByRole("tab", { name: /^Storage/ });
  await tab.click();
  return { tab, panel: settings.getByRole("tabpanel") };
}

/** Grace is removed while Linus stays; returns nothing, the change is in the fake. */
async function removeGrace(page: Page) {
  await page.evaluate(() => {
    const grace = window.fake.addMember("Grace");
    window.fake.addMember("Linus");
    window.fake.handle("remove_member", { member: grace });
  });
}

function card(panel: ReturnType<Page["getByRole"]>) {
  return panel.getByRole("region", { name: /^(Change|Finish changing) the storage key$/ });
}

/** `name`'s device uses the newest key, which the screen finds the next time it looks. */
async function moves(page: Page, name: string) {
  await page.evaluate((who) => window.fake.storageKeys.deviceMoves(window.fake.memberNamed(who)), name);
  await page.clock.fastForward(30_000);
}

async function saveNewKey(panel: ReturnType<Page["getByRole"]>) {
  await panel.getByLabel("Access key ID").fill("NEWKEY");
  await panel.getByLabel("Secret access key").fill("new-secret");
  await panel.getByRole("button", { name: "Save storage settings" }).click();
}

test.beforeEach(async ({ page }) => {
  await page.clock.install();
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("the key change warns that open invites stop working with the old key", async ({ page }) => {
  await removeGrace(page);
  const { panel } = await openStorage(page);
  const rotation = card(panel);
  await saveNewKey(panel);
  await page.getByRole("button", { name: "I saved it" }).click();
  const warning = "Deleting the old key also stops invites made before the change working. Make new ones afterwards.";
  await expect(rotation).toContainText("Let everyone move to the new key");
  await expect(rotation).not.toContainText(warning);

  await page.evaluate(() => window.fake.handle("create_invite", { label: "for Ada" }));

  await expect(rotation).toContainText(warning);
});

test("removing a member walks the admin through changing the storage key", async ({ page }) => {
  await removeGrace(page);
  const { tab, panel } = await openStorage(page);
  await expect(tab).toHaveAccessibleName(/needs attention: Change the storage key/);
  const rotation = card(panel);
  await expect(rotation).toContainText("still has the storage key");
  await expect(rotation).toContainText("Give it Object Read & Write for this bucket only");
  await expect(rotation.getByRole("link", { name: "Cloudflare's API tokens page" }).first()).toBeVisible();
  await expect(rotation.getByRole("button", { name: "I deleted the old key" })).toBeDisabled();

  await saveNewKey(panel);
  await expect(page.getByRole("dialog", { name: "Save your updated recovery kit" })).toContainText(
    "the old one stops working once the old key is gone",
  );
  await page.getByRole("button", { name: "I saved it" }).click();

  await expect(tab).toHaveAccessibleName(/needs attention: Finish changing the storage key/);
  // The form is below the steps: closing the kit goes back up to what's next.
  const next = rotation.getByRole("heading", { name: "Finish changing the storage key" });
  await expect(next).toBeFocused();
  await expect(next).toBeInViewport();
  const list = rotation.getByRole("list", { name: "Moved to the new key" });
  await expect(list.getByRole("listitem").filter({ hasText: "Linus" })).toContainText("Not yet");
  await expect(rotation).toContainText(
    "Deleting the old key now cuts off Linus, until they and another member are online at the same time.",
  );
  await expect(rotation.getByRole("list", { name: "Keys to delete" })).toContainText("AKIDEXAMPLE");
  await moves(page, "Linus");
  await expect(list.getByRole("listitem").filter({ hasText: "Linus" })).toContainText("Moved");
  await expect(rotation).toContainText("Everyone has moved");
  await expect(rotation).not.toContainText("cuts off");

  await page.evaluate(() => {
    window.fake.storageKeys.nextCheck = "still_works";
  });
  await rotation.getByRole("button", { name: "I deleted the old key" }).click();
  await expect(rotation.getByRole("alert")).toContainText("The old key still works");

  await page.evaluate(() => {
    window.fake.storageKeys.nextCheck = "dead";
  });
  await rotation.getByRole("button", { name: "Check again" }).click();
  await expect(rotation).toHaveCount(0);
  await expect(page.getByText("The old key is deleted. Nobody can use it any more.")).toBeVisible();
  await expect(tab).not.toHaveAccessibleName(/needs attention/);
});

test("a kit closed too soon can be shown again until the old key is gone", async ({ page }) => {
  await removeGrace(page);
  const { panel } = await openStorage(page);
  await saveNewKey(panel);
  const dialog = page.getByRole("dialog", { name: "Save your updated recovery kit" });
  await dialog.getByRole("button", { name: "I saved it" }).click();
  await expect(dialog).toHaveCount(0);

  await card(panel).getByRole("button", { name: "Show the new kit" }).click();
  await expect(dialog).toContainText("shyrec3_");
  await dialog.getByRole("button", { name: "I saved it" }).click();
  await expect(card(panel).getByRole("button", { name: "Show the new kit" })).toBeFocused();
});

test("a key change is saved even when the new kit can't be made, which can be tried again", async ({ page }) => {
  await removeGrace(page);
  const { panel } = await openStorage(page);
  await failWith(page, "updated_recovery_kit", "couldn't reach the bucket");
  await saveNewKey(panel);

  const dialog = page.getByRole("dialog", { name: "Save your updated recovery kit" });
  await expect(dialog).toContainText("The change is saved, but the new kit couldn't be made yet.");
  await expect(dialog.getByRole("alert")).toHaveText("couldn't reach the bucket");
  await dialog.getByRole("button", { name: "Try again" }).click();
  await expect(dialog.getByRole("alert")).toHaveText("couldn't reach the bucket");
  await dialog.getByRole("button", { name: "Later" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(card(panel)).toContainText("Let everyone move to the new key");
});

test("who has moved can't be told while the bucket can't be reached, and is looked at again", async ({ page }) => {
  await removeGrace(page);
  const { panel } = await openStorage(page);
  await page.evaluate(() => {
    const answer = window.fake.handle.bind(window.fake);
    window.fake.handle = (command, args) => {
      if (command === "storage_moves") throw "couldn't reach the bucket";
      return answer(command, args);
    };
    window.reachTheBucket = () => {
      window.fake.handle = answer;
    };
  });
  await saveNewKey(panel);
  await page.getByRole("button", { name: "I saved it" }).click();
  const rotation = card(panel);
  await expect(rotation.getByRole("status")).toContainText("Couldn't check who has moved.");
  await expect(rotation).not.toContainText("Everyone has moved");

  await page.evaluate(() => window.reachTheBucket?.());
  await page.clock.fastForward(30_000);

  await expect(rotation.getByRole("list", { name: "Moved to the new key" })).toContainText("Linus");
});

/** Has the first look at who has moved wait for `answerTheFirstLook`, which says everyone has. */
async function holdTheFirstLook(page: Page) {
  await page.evaluate(() => {
    const answer = window.fake.handle.bind(window.fake);
    let isFirst = true;
    window.fake.handle = (command, args) => {
      if (command !== "storage_moves" || !isFirst) return answer(command, args);
      isFirst = false;
      const everyoneHas = window.fake.storageKeys.moves().map((device) => ({ ...device, has_moved: true }));
      return new Promise((resolve) => {
        window.answerTheFirstLook = () => resolve(everyoneHas);
      });
    };
  });
}

test("who has moved is shown even when the bucket takes longer than the time between two looks", async ({ page }) => {
  await removeGrace(page);
  await page.evaluate(() => window.fake.handle("update_storage", { region: "auto", accessKeyId: "NEWKEY" }));
  await holdTheFirstLook(page);
  const { panel } = await openStorage(page);
  await expect.poll(() => page.evaluate(() => window.answerTheFirstLook !== undefined)).toBe(true);
  await page.clock.fastForward(45_000);
  await expect(card(panel)).toContainText("Checking who has moved…");

  await page.evaluate(() => window.answerTheFirstLook?.());

  await expect(card(panel)).toContainText("Everyone has moved to the new key");
});

test("a slow answer from before the key changed doesn't say everyone has moved", async ({ page }) => {
  await removeGrace(page);
  await holdTheFirstLook(page);
  const { panel } = await openStorage(page);
  await expect.poll(() => page.evaluate(() => window.answerTheFirstLook !== undefined)).toBe(true);
  await saveNewKey(panel);
  await page.getByRole("button", { name: "I saved it" }).click();
  const rotation = card(panel);
  const linus = rotation.getByRole("list", { name: "Moved to the new key" }).getByRole("listitem");
  await expect(linus).toContainText("Not yet");

  await page.evaluate(() => window.answerTheFirstLook?.());

  await page.clock.runFor(1_000);
  await expect(linus).toContainText("Not yet");
  await expect(rotation).not.toContainText("Everyone has moved");
});

test("on Backblaze the new key is made without the right to delete old versions", async ({ page }) => {
  await page.evaluate(() => {
    window.fake.storageKeys.provider = "b2";
  });
  await removeGrace(page);
  const { panel } = await openStorage(page);
  const rotation = card(panel);
  // The console's Read and Write preset includes deleteFiles, which destroys history.
  await expect(rotation).toContainText("b2 key create --bucket");
  await expect(rotation).toContainText("listBuckets,listFiles,readFiles,writeFiles");
  await expect(rotation).not.toContainText("Read and Write");
});

test("a check that can't reach the bucket says it will try again by itself", async ({ page }) => {
  await removeGrace(page);
  const { panel } = await openStorage(page);
  await saveNewKey(panel);
  await page.getByRole("button", { name: "I saved it" }).click();
  await page.evaluate(() => {
    window.fake.storageKeys.nextCheck = "unknown";
  });
  await card(panel).getByRole("button", { name: "I deleted the old key" }).click();
  await expect(card(panel)).toContainText("Couldn't reach the bucket to check. The app tries again every 10 minutes.");
});

test("stopping asks first, and says the key may still work", async ({ page }) => {
  await removeGrace(page);
  const { tab, panel } = await openStorage(page);
  await card(panel).getByRole("button", { name: "Don't change the key" }).click();
  const confirm = page.getByRole("dialog", { name: "Stop changing the storage key?" });
  await expect(confirm).toContainText("The key may still work for whoever you removed");
  await confirm.getByRole("button", { name: "Stop" }).click();
  await expect(card(panel)).toHaveCount(0);
  await expect(tab).not.toHaveAccessibleName(/needs attention/);
});

test("members never see the key change", async ({ page }) => {
  await page.goto("?start=member");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await expect(settings.getByRole("tab", { name: "Profile" })).toBeVisible();
  await expect(settings.getByRole("tab", { name: /^Storage/ })).toHaveCount(0);
  await expect(page.getByRole("status").filter({ hasText: "only the admin" })).toHaveCount(0);
});
