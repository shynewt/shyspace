/** Giving each device its own access to a bucket at Cloudflare R2, instead of one key everyone shares. */
import { expect, type Locator, type Page, test } from "@playwright/test";
import { failWith, openedLinks, recordOpenedLinks } from "./support";

const SHARED_KEY = "AKIDEXAMPLE";

async function openStorage(page: Page): Promise<Locator> {
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await settings.getByRole("tab", { name: /^Storage/ }).click();
  return settings.getByRole("tabpanel");
}

/** The workspace's bucket is at R2, and Grace and Linus are in it; Linus has two devices. */
async function startOnR2(page: Page) {
  await page.evaluate(() => {
    window.fake.useR2();
    window.fake.addMember("Grace");
    const linus = window.fake.addMember("Linus");
    window.fake.memberDevices.link(linus, { linkedMs: Date.now() });
  });
}

function keyFields(within: Locator, name: "Main key" | "Members' key") {
  const group = within.getByRole("group", { name });
  return { id: group.getByLabel("Access key ID"), secret: group.getByLabel("Secret access key") };
}

async function fillKey(within: Locator, name: "Main key" | "Members' key", id: string, secret = "a-secret") {
  const fields = keyFields(within, name);
  await fields.id.fill(id);
  await fields.secret.fill(secret);
}

/** One of `name`'s devices uses the newest keys, which the screen finds the next time it looks. */
async function moveOver(page: Page, name: string) {
  await page.evaluate((who) => window.fake.storageKeys.deviceMoves(window.fake.memberNamed(who)), name);
  await page.clock.fastForward(30_000);
}

async function removeGrace(page: Page) {
  await page.evaluate(() => window.fake.handle("remove_member", { member: window.fake.memberNamed("Grace") }));
}

function attention(page: Page): Locator {
  return page.getByRole("dialog", { name: "Settings" }).getByRole("img", { name: /Storage needs attention/ });
}

/** Set up from start to the point where everyone is moving over. */
async function setUp(page: Page, panel: Locator) {
  await panel.getByRole("button", { name: "Set up" }).click();
  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  await fillKey(dialog, "Main key", "MAIN");
  await fillKey(dialog, "Members' key", "MEMBERS");
  await dialog.getByRole("button", { name: "Check keys and start" }).click();
  await page.getByRole("button", { name: "I saved it" }).click();
}

test.beforeEach(async ({ page }) => {
  await page.clock.install();
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("the admin sets it up in one sitting, and it finishes by itself once everyone has moved", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  const offer = panel.getByRole("region", { name: "Give each device its own access" });
  await expect(offer).toContainText("Everyone here shares one storage key");
  await offer.getByRole("button", { name: "Set up" }).click();

  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  await expect(dialog).toContainText(
    "Make one called “shyspace main” with Object Read & Write, and one called “shyspace members” with Object Read only, both for team only.",
  );
  await recordOpenedLinks(page);
  await dialog.getByRole("link", { name: "Cloudflare's API tokens page" }).click();
  expect(await openedLinks(page)).toEqual(["https://dash.cloudflare.com/?to=/:account/r2/api-tokens"]);
  const start = dialog.getByRole("button", { name: "Check keys and start" });
  await expect(start).toBeDisabled();
  await fillKey(dialog, "Main key", "MAIN");
  await expect(start).toBeDisabled();
  await fillKey(dialog, "Members' key", "MEMBERS");
  await expect(keyFields(dialog, "Main key").secret).toHaveAttribute("type", "password");
  await start.click();

  // The kit takes the form's place, though the card that opened it is gone by now.
  const kit = page.getByRole("dialog", { name: "Save your updated recovery kit" });
  await expect(kit).toContainText("shyrec3_");
  await expect(kit.getByRole("button", { name: "I saved it" })).not.toBeFocused();
  await kit.getByRole("button", { name: "I saved it" }).click();
  await expect(page.getByRole("dialog", { name: "Save your updated recovery kit" })).toHaveCount(0);

  const moving = panel.getByRole("region", { name: "Moving everyone over" });
  const moves = moving.getByRole("list", { name: "Moved over" }).getByRole("listitem");
  await expect(moves.filter({ hasText: "Grace" })).toContainText("Not yet");
  await moveOver(page, "Linus");
  await expect(moves.filter({ hasText: "Linus" })).toContainText("1 of 2 devices");
  await moveOver(page, "Linus");
  await expect(moves.filter({ hasText: "Linus" })).toContainText("Moved");
  await moveOver(page, "Grace");

  await expect(moving).toHaveCount(0);
  await expect(panel.getByRole("region", { name: "Delete the old storage key" })).toContainText(
    "Each device has its own access now",
  );
});

test("a click beside the dialog loses neither the typed keys nor the new recovery kit", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  await panel.getByRole("button", { name: "Set up" }).click();
  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  await fillKey(dialog, "Main key", "MAIN");
  await fillKey(dialog, "Members' key", "MEMBERS");
  await page.mouse.click(5, 300);
  await expect(keyFields(dialog, "Main key").id).toHaveValue("MAIN");

  await dialog.getByRole("button", { name: "Check keys and start" }).click();
  const kit = page.getByRole("dialog", { name: "Save your updated recovery kit" });
  await expect(kit).toContainText("shyrec3_");
  await page.mouse.click(5, 300);
  await expect(kit).toContainText("shyrec3_");
});

test("neither Escape nor a workspace's number key loses typed keys or the new recovery kit", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  await panel.getByRole("button", { name: "Set up" }).click();
  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  await keyFields(dialog, "Main key").id.fill("MAIN");
  await page.keyboard.press("Escape");
  await page.keyboard.press("Control+1");
  await expect(keyFields(dialog, "Main key").id).toHaveValue("MAIN");

  await fillKey(dialog, "Main key", "MAIN");
  await fillKey(dialog, "Members' key", "MEMBERS");
  await dialog.getByRole("button", { name: "Check keys and start" }).click();
  const kit = page.getByRole("dialog", { name: "Save your updated recovery kit" });
  await expect(kit).toContainText("shyrec3_");
  await page.keyboard.press("Escape");
  await page.keyboard.press("Control+1");
  await expect(kit).toContainText("shyrec3_");
  await kit.getByRole("button", { name: "I saved it" }).click();
  await expect(kit).toHaveCount(0);
});

test("the change goes on when the new recovery kit can't be made right away", async ({ page }) => {
  await startOnR2(page);
  await failWith(page, "updated_recovery_kit", "couldn't reach the bucket");
  const panel = await openStorage(page);
  await panel.getByRole("button", { name: "Set up" }).click();
  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  await fillKey(dialog, "Main key", "MAIN");
  await fillKey(dialog, "Members' key", "MEMBERS");
  await dialog.getByRole("button", { name: "Check keys and start" }).click();

  const kit = page.getByRole("dialog", { name: "Save your updated recovery kit" });
  await expect(kit).toContainText("The change is saved");
  await kit.getByRole("button", { name: "Later" }).click();
  await expect(panel.getByRole("region", { name: "Moving everyone over" })).toBeVisible();
});

test("the shared key is deleted last, once everyone has the new one", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  await setUp(page, panel);
  await panel.getByRole("button", { name: "Finish without them…" }).click();
  await page.getByRole("dialog", { name: "Finish without Grace and Linus?" }).getByText("Finish now").click();

  const old = panel.getByRole("region", { name: "Delete the old storage key" });
  await expect(old).toContainText("removed members too");
  await expect(old).toContainText(
    "Deleting the old key now cuts off Grace and Linus, until they and another member are online at the same time.",
  );
  await expect(attention(page)).toHaveAccessibleName(/Delete the old storage key/);
  for (const name of ["Grace", "Linus", "Linus"]) await moveOver(page, name);
  await expect(old).not.toContainText("cuts off");
  await expect(old).toContainText("On Cloudflare's API tokens page, delete this key.");
  await expect(old.getByRole("list", { name: "Keys to delete" })).toContainText(SHARED_KEY);
  await old.getByRole("button", { name: "I deleted the old key" }).click();

  await expect(page.getByText("The old key is deleted. Nobody can use it any more.")).toBeVisible();
  await expect(old).toHaveCount(0);
  await expect(panel).toContainText("Each device has its own access.");
});

test("a key made with the wrong permission says so, and nothing typed is lost", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  await panel.getByRole("button", { name: "Set up" }).click();
  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  const start = dialog.getByRole("button", { name: "Check keys and start" });
  await fillKey(dialog, "Main key", "MAIN");

  await fillKey(dialog, "Members' key", "MEMBERS", "read-write-secret");
  await start.click();
  await expect(dialog.getByRole("alert")).toContainText("make one with “Object Read only” permission");

  await fillKey(dialog, "Members' key", "MAIN");
  await start.click();
  await expect(dialog.getByRole("alert")).toContainText("both keys are the same one");

  await fillKey(dialog, "Members' key", SHARED_KEY);
  await start.click();
  await expect(dialog.getByRole("alert")).toContainText("make two new ones");
  await expect(keyFields(dialog, "Main key").id).toHaveValue("MAIN");
  await expect(keyFields(dialog, "Main key").secret).toHaveValue("a-secret");
});

test("going back to one key asks first, then shows the kit that works again", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  await setUp(page, panel);
  await panel.getByRole("button", { name: "Go back to one key…" }).click();
  const confirm = page.getByRole("dialog", { name: "Go back to one shared key?" });
  await expect(confirm).toContainText("Everyone keeps using the key they have now");
  await confirm.getByRole("button", { name: "Go back" }).click();

  const kit = page.getByRole("dialog", { name: "Save your updated recovery kit" });
  await expect(kit).toContainText("shyrec3_");
  await expect(kit).toContainText("You're back to one shared key.");
  await expect(kit).toContainText("Keep the shared key.");
  await page.getByRole("button", { name: "I saved it" }).click();
  await expect(panel.getByRole("button", { name: "Set up" })).toBeVisible();
  await expect(panel.getByLabel("Access key ID")).toHaveValue(SHARED_KEY);
});

test("a removal offers it in place of changing the shared key once more", async ({ page }) => {
  await startOnR2(page);
  await removeGrace(page);
  const panel = await openStorage(page);
  await expect(attention(page)).toHaveAccessibleName(/Change the storage key/);
  const card = panel.getByRole("region", { name: "Change the storage key" });
  await expect(card).toHaveCount(1);
  await expect(card).toContainText("Give each device its own access instead");
  await expect(card.getByRole("button", { name: "Don't change the key" })).toBeVisible();
  await setUp(page, panel);

  await expect(panel.getByRole("region")).toHaveCount(3);
  await expect(panel.getByRole("region", { name: "Moving everyone over" })).toContainText(
    "Until then, someone you removed could still delete files.",
  );
  // It finishes by itself, so there's nothing to do.
  await expect(attention(page)).toHaveCount(0);
});

test("a shared key already changed is finished first, before each device can get its own access", async ({ page }) => {
  await startOnR2(page);
  await removeGrace(page);
  await page.evaluate(() => window.fake.handle("update_storage", { region: "auto", accessKeyId: "NEWKEY" }));
  const panel = await openStorage(page);

  const card = panel.getByRole("region", { name: "Finish changing the storage key" });
  await expect(card.getByRole("button", { name: "Don't delete it" })).toBeVisible();
  await expect(panel.getByRole("button", { name: "Set up" })).toHaveCount(0);
});

test("going back after losing a phone still asks to delete the main key it had", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  await setUp(page, panel);
  await page.evaluate(() => window.fake.storageKeys.loseDeviceWithMainKey());
  await expect(panel.getByRole("region", { name: "Replace the main key" })).toBeVisible();
  await panel.getByRole("button", { name: "Go back to one key…" }).click();
  await page.getByRole("dialog", { name: "Go back to one shared key?" }).getByText("Go back", { exact: true }).click();
  await page.getByRole("button", { name: "I saved it" }).click();

  const old = panel.getByRole("region", { name: "Delete the old main key" });
  await expect(old).toContainText("It isn't used any more.");
  await expect(old.getByRole("list", { name: "Keys to delete" })).toContainText("MAIN");
  await expect(attention(page)).toHaveAccessibleName(/Delete the old main key/);
  // Stopping here would forget that the shared key has to change too.
  await expect(old.getByRole("button", { name: "Don't delete it" })).toHaveCount(0);
  await old.getByRole("button", { name: "I deleted the old key" }).click();

  await expect(panel.getByRole("region", { name: "Change the storage key" })).toBeVisible();
});

test("keys of both kinds left to delete are named together", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  await setUp(page, panel);
  await panel.getByRole("button", { name: "Finish without them…" }).click();
  await page.getByRole("dialog", { name: "Finish without Grace and Linus?" }).getByText("Finish now").click();
  await panel.getByRole("button", { name: "Replace the main key" }).click();
  const dialog = page.getByRole("dialog", { name: "Replace the main key" });
  await fillKey(dialog, "Main key", "MAIN2");
  await dialog.getByRole("button", { name: "Check key and save" }).click();

  const old = panel.getByRole("region", { name: "Delete the old keys" });
  const keys = old.getByRole("list", { name: "Keys to delete" }).getByRole("listitem");
  await expect(keys).toHaveText([/Shared key\s*AKIDEXAMPLE/, /Main key\s*MAIN$/]);
  await page.evaluate(() => {
    window.fake.storageKeys.nextCheck = "still_works";
  });
  await old.getByRole("button", { name: "I deleted them" }).click();
  await expect(old.getByRole("alert")).toContainText("One of these still works.");
});

test("removing someone asks for no new key once each device has its own access", async ({ page }) => {
  await startOnR2(page);
  await page.evaluate(() => window.fake.storageKeys.startOn("MAIN"));
  await removeGrace(page);
  const panel = await openStorage(page);

  await expect(panel).toContainText("Each device has its own access.");
  await expect(panel.getByRole("button", { name: "I deleted the old key" })).toHaveCount(0);
  await expect(panel.getByLabel("Secret access key")).toHaveCount(0);
});

test("a device of the admin's own that's removed takes the main key with it, so that one is replaced", async ({
  page,
}) => {
  await startOnR2(page);
  await page.evaluate(() => window.fake.storageKeys.startOn("MAIN"));
  await page.evaluate(() => window.fake.storageKeys.loseDeviceWithMainKey());
  const panel = await openStorage(page);
  await expect(attention(page)).toHaveAccessibleName(/Replace the main key/);
  const card = panel.getByRole("region", { name: "Replace the main key" });
  await expect(card).toContainText("The device you removed had the main key");
  await expect(panel).not.toContainText("you don't need to change any key");
  await card.getByRole("button", { name: "Replace the main key…" }).click();

  const dialog = page.getByRole("dialog", { name: "Replace the main key" });
  await expect(dialog).toContainText("Give it Object Read & Write for this bucket only");
  await fillKey(dialog, "Main key", "MAIN2", "wrong-secret");
  await dialog.getByRole("button", { name: "Check key and save" }).click();
  await expect(dialog.getByRole("alert")).toContainText("refused these keys");
  await fillKey(dialog, "Main key", "MAIN2");
  await dialog.getByRole("button", { name: "Check key and save" }).click();

  await expect(dialog).toHaveCount(0);
  const old = panel.getByRole("region", { name: "Delete the old main key" });
  await expect(old).toContainText("anyone who has it can still use it, such as a lost device");
  // Nobody else had it, so there's nobody to wait for, and the recovery kit never held it.
  await expect(old.getByRole("list", { name: "Moved to the new key" })).toHaveCount(0);
  await expect(old.getByRole("button", { name: "Show the new kit" })).toHaveCount(0);
  await old.getByRole("button", { name: "I deleted the old key" }).click();
  await expect(old).toHaveCount(0);
  await expect(panel.getByRole("list", { name: "Storage keys" })).toContainText("MAIN2");
});

test("either key can be replaced, and an old one that only reads is no alarm", async ({ page }) => {
  await startOnR2(page);
  await page.evaluate(() => window.fake.storageKeys.startOn("MAIN"));
  await page.evaluate(() => window.fake.handle("create_invite", { label: "for Ada" }));
  const panel = await openStorage(page);
  await panel.getByRole("button", { name: "Replace the members' key" }).click();
  const dialog = page.getByRole("dialog", { name: "Replace the members' key" });
  await expect(dialog).toContainText("Give it Object Read only for this bucket only");
  await fillKey(dialog, "Members' key", "MEMBERS2");
  await dialog.getByRole("button", { name: "Check key and save" }).click();
  await page.getByRole("button", { name: "I saved it" }).click();

  const old = panel.getByRole("region", { name: "Delete the old members' key" });
  await expect(old).toContainText("there's no hurry");
  await expect(old).not.toContainText("stops invites");
  await expect(panel.getByRole("list", { name: "Storage keys" })).toContainText("MEMBERS2");
  await expect(attention(page)).toHaveCount(0);

  await old.getByRole("button", { name: "Don't delete it" }).click();
  await page.getByRole("dialog", { name: "Keep the old key?" }).getByRole("button", { name: "Keep it" }).click();
  await expect(old).toHaveCount(0);
});

test("other providers never see any of it", async ({ page }) => {
  const panel = await openStorage(page);
  await expect(panel.getByLabel("Access key ID")).toHaveValue(SHARED_KEY);
  await expect(panel).not.toContainText("its own access");
});

test("it can all be done from the keyboard, and closing gives focus back", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  const setUpButton = panel.getByRole("button", { name: "Set up" });
  await setUpButton.focus();
  await page.keyboard.press("Enter");
  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(setUpButton).toBeFocused();

  await page.keyboard.press("Enter");
  await keyFields(dialog, "Main key").id.focus();
  for (const text of ["MAIN", "main-secret", "MEMBERS", "members-secret"]) {
    await page.keyboard.type(text);
    await page.keyboard.press("Tab");
  }
  await keyFields(dialog, "Members' key").secret.press("Enter");
  await expect(page.getByRole("dialog", { name: "Save your updated recovery kit" })).toBeVisible();
});

test("Escape the moment the setup opens closes the setup, not the settings under it", async ({ page }) => {
  await startOnR2(page);
  const panel = await openStorage(page);
  const setUpButton = panel.getByRole("button", { name: "Set up" });
  await setUpButton.focus();
  await setUpButton.evaluate(async (button) => {
    const setupOpened = new Promise<void>((resolve) => {
      new MutationObserver((_, observer) => {
        if (document.querySelectorAll("[role=dialog]").length < 2) return;
        observer.disconnect();
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
        resolve();
      }).observe(document.body, { childList: true, subtree: true });
    });
    if (button instanceof HTMLElement) button.click();
    await setupOpened;
  });

  await expect(page.getByRole("dialog", { name: "Give each device its own access" })).toHaveCount(0);
  await expect(setUpButton).toBeVisible();
});

test("the setup fits a narrow window without scrolling sideways", async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 520 });
  await startOnR2(page);
  const panel = await openStorage(page);
  await panel.getByRole("button", { name: "Set up" }).click();
  const dialog = page.getByRole("dialog", { name: "Give each device its own access" });
  const start = dialog.getByRole("button", { name: "Check keys and start" });
  await start.scrollIntoViewIfNeeded();
  await expect(start).toBeInViewport({ ratio: 1 });
  expect(await dialog.evaluate((element) => element.scrollWidth - element.clientWidth)).toBeLessThanOrEqual(0);
});
