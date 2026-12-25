import { expect, type Page, test } from "@playwright/test";

async function openDevices(page: Page) {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await settings.getByRole("tab", { name: "Devices" }).click();
  return settings;
}

async function openLinkDialog(page: Page) {
  const settings = await openDevices(page);
  await settings.getByRole("button", { name: "Link a device" }).click();
  return page.getByRole("dialog", { name: "Link a device" });
}

test("your devices list this one first, with nothing to remove when it's your only one", async ({ page }) => {
  const settings = await openDevices(page);

  await expect(settings.getByText("This device", { exact: true })).toBeVisible();
  await expect(settings.getByText("Active now", { exact: true })).toBeVisible();
  await expect(settings.getByRole("button", { name: "Remove this device" })).toHaveCount(0);
});

test("linking shows a code to scan or copy, and what the new device will see", async ({ page }) => {
  const dialog = await openLinkDialog(page);

  await expect(dialog.getByRole("img", { name: "The link code, to scan on your new device" })).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Copy the link code" })).toBeVisible();
  await expect(dialog.getByText("not private channels or DMs yet")).toBeVisible();
});

test("the link code shows on one line, whole and selectable, named and out of the tab order", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  const line = dialog.getByRole("textbox", { name: "The link code" });

  const code = await line.inputValue();
  expect(code).toMatch(/^shyl3_/);
  expect(code.length).toBeGreaterThan(1000);
  await expect(line).toHaveAttribute("readonly");
  await expect(line).toHaveAttribute("tabindex", "-1");
  const box = await line.boundingBox();
  expect(box?.height).toBeLessThanOrEqual(40);

  await line.selectText();
  const selection = await line.evaluate((field: HTMLInputElement) => [field.selectionStart, field.selectionEnd]);
  expect(selection).toEqual([0, code.length]);
});

test("a link code too long for a QR code shows only the line to copy, with a note", async ({ page }) => {
  const settings = await openDevices(page);
  await page.evaluate(() => {
    window.fake.devices.codeCharacters = 4_000;
  });
  await settings.getByRole("button", { name: "Link a device" }).click();
  const dialog = page.getByRole("dialog", { name: "Link a device" });

  await expect(dialog.getByText("This code can't be shown as a QR code. Copy it instead.")).toBeVisible();
  await expect(dialog.getByRole("img")).toHaveCount(0);
  expect(await dialog.getByRole("textbox", { name: "The link code" }).inputValue()).toHaveLength(4_000);
  await expect(dialog.getByRole("button", { name: "Copy the link code" })).toBeVisible();
});

test("in a laptop's maximised window the link dialog fits without scrolling", async ({ page }) => {
  await page.setViewportSize({ width: 1366, height: 680 });
  await page.emulateMedia({ reducedMotion: "reduce" });
  const dialog = await openLinkDialog(page);
  await expect(dialog.getByRole("img", { name: "The link code, to scan on your new device" })).toBeVisible();

  expect(await dialog.evaluate((element) => element.scrollHeight - element.clientHeight)).toBe(0);
  await expect(dialog.getByRole("button", { name: "Close" })).toBeInViewport({ ratio: 1 });
});

/** The code's size in CSS pixels, and how many device pixels each of its squares takes when painted. */
async function measureQrCode(page: Page) {
  const code = page.getByRole("img", { name: "The link code, to scan on your new device" });
  const box = await code.boundingBox();
  if (!box) throw new Error("the code isn't drawn");
  const side = Number((await code.getAttribute("viewBox"))?.split(" ")[2]);
  const devicePixelRatio = await page.evaluate(() => window.devicePixelRatio);
  // Layout keeps sizes in fractions of a pixel; painting rounds them to device pixels.
  return { size: box.width, devicePixelsPerSquare: Math.round(box.width * devicePixelRatio) / side, box };
}

for (const devicePixelRatio of [1, 1.25, 2]) {
  test.describe(`at ${devicePixelRatio}x`, () => {
    test.use({ deviceScaleFactor: devicePixelRatio });

    test("each square of the link code takes the same whole number of device pixels, at least 3", async ({ page }) => {
      // The dialog's opening scale would skew the measure.
      await page.emulateMedia({ reducedMotion: "reduce" });
      await openLinkDialog(page);
      const { size, devicePixelsPerSquare } = await measureQrCode(page);

      expect(size).toBeGreaterThanOrEqual(280);
      expect(devicePixelsPerSquare).toBeGreaterThanOrEqual(3);
      expect(Number.isInteger(devicePixelsPerSquare)).toBe(true);
    });
  });
}

for (const colorScheme of ["light", "dark"] as const) {
  test(`in the smallest window, in ${colorScheme}, the link dialog shows the whole code on white`, async ({ page }) => {
    await page.setViewportSize({ width: 640, height: 560 });
    await page.emulateMedia({ colorScheme, reducedMotion: "reduce" });
    const dialog = await openLinkDialog(page);
    const { size, box } = await measureQrCode(page);

    expect(size).toBeCloseTo(280, 0);
    const dialogBox = await dialog.boundingBox();
    if (!dialogBox) throw new Error("the dialog isn't drawn");
    expect(box.y).toBeGreaterThanOrEqual(dialogBox.y);
    expect(box.y + box.height).toBeLessThanOrEqual(dialogBox.y + dialogBox.height);
    expect(dialogBox.y + dialogBox.height).toBeLessThanOrEqual(560);
    await expect(dialog.getByRole("button", { name: "Copy the link code" })).toBeInViewport({ ratio: 1 });
    const code = dialog.getByRole("img", { name: "The link code, to scan on your new device" });
    await expect(code).toHaveCSS("background-color", "rgb(255, 255, 255)");
    await expect(code).toHaveCSS("color", "rgb(0, 0, 0)");
  });
}

test("picking the new device's number links it, and it shows as linking", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await page.evaluate(() => window.fake.devices.newDeviceAsks());

  await expect(dialog.getByRole("heading", { name: "Tap the number your new device shows" })).toBeFocused();
  const choices = dialog.getByRole("group", { name: "Tap the number your new device shows" });
  await expect(choices.getByRole("button")).toHaveCount(3);
  await choices.getByRole("button", { name: "482, 917" }).click();

  await expect(dialog.getByText("Linked. Your new device can read now")).toBeVisible();
  await dialog.getByRole("button", { name: "Done" }).click();
  await expect(page.getByText("Linking… It can send once your workspace adds it.")).toBeVisible();
});

test("a wrong number ends the link, and a new code starts again", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await page.evaluate(() => window.fake.devices.newDeviceAsks());
  const choices = dialog.getByRole("group", { name: "Tap the number your new device shows" });

  await choices.getByRole("button", { name: "305, 116" }).click();

  await expect(dialog.getByText("That wasn't the number. Start again with a new code.")).toBeVisible();
  await dialog.getByRole("button", { name: "New code" }).click();
  await expect(dialog.getByRole("button", { name: "Copy the link code" })).toBeVisible();
});

test("none of these stops the link", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await page.evaluate(() => window.fake.devices.newDeviceAsks());

  await dialog.getByRole("button", { name: "None of these" }).click();

  await expect(dialog.getByText("Stopped. Nothing was shared.")).toBeVisible();
  expect(await page.evaluate(() => window.fake.devices.hasOpenCode)).toBe(false);
});

test("closing the dialog stops the link", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await expect(dialog.getByRole("button", { name: "Copy the link code" })).toBeVisible();

  await dialog.getByRole("button", { name: "Close" }).click();

  await expect(dialog).toHaveCount(0);
  await expect.poll(() => page.evaluate(() => window.fake.devices.hasOpenCode)).toBe(false);
});

test("removing a device that linked others offers removing only it, or them too", async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() =>
    window.fake.devices.setDevices([
      { id: "a".repeat(64), platform: "Android", linked_ms: Date.UTC(2026, 11, 3), linked_devices: ["b".repeat(64)] },
      { id: "b".repeat(64), platform: "Linux", linked_ms: Date.UTC(2026, 11, 4), has_no_activity_seen: true },
    ]),
  );
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await settings.getByRole("tab", { name: "Devices" }).click();

  await settings.getByRole("button", { name: /Remove Android, linked/ }).click();

  const confirm = page.getByRole("dialog", { name: /Remove "Android, linked/ });
  await expect(confirm.getByText(/It linked: Linux, linked/)).toBeVisible();
  await expect(confirm.getByRole("button", { name: "Also remove the devices it linked" })).toBeVisible();
  await confirm.getByRole("button", { name: "Remove this one" }).click();
  await expect(settings.getByText("Removing… finishes when your workspace confirms.")).toBeVisible();
});

test("a device linked from another of yours shows in the inbox until you've seen it", async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() =>
    window.fake.devices.setNotices([
      { device: "c".repeat(64), kind: "linked", platform: "Android", at_ms: Date.now(), is_seen: false },
    ]),
  );

  await page.getByRole("button", { name: /^Inbox/ }).click();
  const section = page.getByRole("region", { name: "Your devices" });
  await expect(section.getByText("A new device can use shyspace as you")).toBeVisible();
  await expect(section.getByText(/Android, linked from another of your devices/)).toBeVisible();

  await section.getByRole("button", { name: "Got it" }).click();
  await expect(section).toHaveCount(0);
  expect(await page.evaluate(() => window.fake.devices.seenNotices)).toBe(true);
});

test("review devices opens Settings at Devices", async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() =>
    window.fake.devices.setNotices([
      { device: "c".repeat(64), kind: "removed", platform: null, at_ms: Date.now(), is_seen: false },
    ]),
  );
  await page.getByRole("button", { name: /^Inbox/ }).click();

  await page.getByRole("button", { name: "Review devices" }).click();

  const settings = page.getByRole("dialog", { name: "Settings" });
  await expect(settings.getByRole("tab", { name: "Devices" })).toHaveAttribute("aria-selected", "true");
});

test("a notice arriving while the app runs shows a desktop notification; older ones don't", async ({ page }) => {
  await page.addInitScript(() => {
    window.prepareFake = (fake) => {
      fake.devices.setNotices([
        { device: "d".repeat(64), kind: "removed", platform: "Linux", at_ms: Date.UTC(2026, 10, 20), is_seen: false },
      ]);
    };
  });
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();

  await page.evaluate(() =>
    window.fake.devices.setNotices([
      { device: "d".repeat(64), kind: "removed", platform: "Linux", at_ms: Date.UTC(2026, 10, 20), is_seen: false },
      { device: "e".repeat(64), kind: "linked", platform: "Android", at_ms: Date.now(), is_seen: false },
    ]),
  );

  await expect
    .poll(() => page.evaluate(() => window.fake.alertsShown.map((alert) => alert.title)))
    .toEqual(["A new device can use shyspace as you"]);
});

test("a notice in a workspace that isn't shown alerts too", async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  const team = await page.evaluate(() => window.fake.workspaces.add("Team"));
  await expect(page.getByRole("button", { name: /^Team/ })).toBeVisible();

  await page.evaluate(
    (id) =>
      window.fake.devices.setNoticesIn(id, [
        { device: "f".repeat(64), kind: "linked", platform: "Android", at_ms: Date.UTC(2026, 10, 27), is_seen: false },
      ]),
    team,
  );

  await expect
    .poll(() => page.evaluate(() => window.fake.alertsShown.map((alert) => alert.title)))
    .toEqual(["A new device can use shyspace as you"]);
  expect(await page.evaluate(() => window.fake.alertWorkspaces)).toEqual([team]);
});

test("on a linked device, your first device's row says why it can't be removed from here", async ({ page }) => {
  await page.addInitScript(() => {
    window.prepareFake = (fake) => {
      fake.devices.isThisLinked = true;
    };
  });
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() =>
    window.fake.devices.setDevices([{ id: "a".repeat(64), is_first_device: true, platform: "Linux" }]),
  );
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await settings.getByRole("tab", { name: "Devices" }).click();

  await expect(settings.getByText("Remove this one from that device, or ask your admin.")).toBeVisible();
  await expect(settings.getByRole("button", { name: /^Remove Linux/ })).toHaveCount(0);
  await settings.getByRole("button", { name: "Remove this device" }).click();
  await expect(page.getByRole("dialog", { name: "Remove this device?" })).toContainText(
    "Once your workspace confirms, shyspace deletes the workspace from this device. Your other devices keep it.",
  );
});

test("removing another device of yours says what happens to what it holds", async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() => window.fake.devices.setDevices([{ id: "a".repeat(64), platform: "Linux" }]));
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await settings.getByRole("tab", { name: "Devices" }).click();

  await settings.getByRole("button", { name: /^Remove Linux/ }).click();

  await expect(page.getByRole("dialog", { name: /^Remove "Linux/ })).toContainText(
    "Once your workspace confirms, it stops getting messages and can't send as you. The next time it's online, it deletes its copy of the workspace. If it never comes online, it keeps what it had.",
  );
});

test("linking is refused, in the core's words, with five devices or after the day's links", async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() =>
    window.fake.devices.setDevices([1, 2, 3, 4].map((n) => ({ id: String(n).repeat(64), platform: "Linux" as const }))),
  );
  let dialog = await openLinkDialogFrom(page);
  await expect(dialog.getByText("you already have 5 devices; remove one to link another")).toBeVisible();
  await dialog.getByRole("button", { name: "Close" }).click();

  await page.evaluate(() => {
    window.fake.devices.setDevices([]);
    window.fake.devices.hasReachedDailyLimit = true;
  });
  dialog = await openLinkDialogFrom(page);
  await expect(dialog.getByText("you've linked several devices today; try again tomorrow")).toBeVisible();
});

async function openLinkDialogFrom(page: Page) {
  const settings = page.getByRole("dialog", { name: "Settings" });
  if (!(await settings.isVisible())) {
    await page.keyboard.press("Control+,");
    await settings.getByRole("tab", { name: "Devices" }).click();
  }
  await settings.getByRole("button", { name: "Link a device" }).click();
  return page.getByRole("dialog", { name: "Link a device" });
}

test("polls that can't reach the workspace show one quiet line, not an error each time", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await page.evaluate(() => {
    window.fake.devices.pendingLinkFailures = 3;
  });

  await expect(
    dialog.getByText("Can't reach your workspace right now. Still watching for your new device…"),
  ).toBeVisible();
  await expect
    .poll(() => page.evaluate(() => window.fake.devices.pendingLinkPolls), { timeout: 10_000 })
    .toBeGreaterThan(3);
  await expect(page.getByRole("alert")).toHaveCount(0);
  await expect(dialog.getByText("Open shyspace on your new device, then scan or paste this code.")).toBeVisible();
});

test("a confirmation kept but not finished says linked, finishing", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await page.evaluate(() => {
    window.fake.devices.doesConfirmFinishLater = true;
    window.fake.devices.newDeviceAsks();
  });

  await dialog
    .getByRole("group", { name: "Tap the number your new device shows" })
    .getByRole("button", { name: "482, 917" })
    .click();

  await expect(
    dialog.getByText("Linked, finishing… It goes on as soon as your workspace can be reached."),
  ).toBeVisible();
});

test("the result of a pick takes focus, so it is read out", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await page.evaluate(() => window.fake.devices.newDeviceAsks());

  await dialog
    .getByRole("group", { name: "Tap the number your new device shows" })
    .getByRole("button", { name: "305, 116" })
    .click();

  await expect(dialog.getByText("That wasn't the number. Start again with a new code.")).toBeFocused();
});

test("not you? opens the remove confirm for that device, and unseen notices count in the inbox", async ({ page }) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() => {
    window.fake.devices.setDevices([{ id: "c".repeat(64), platform: "Android", linked_ms: Date.UTC(2026, 10, 27) }]);
    window.fake.devices.setNotices([
      { device: "c".repeat(64), kind: "linked", platform: "Android", at_ms: Date.UTC(2026, 10, 27), is_seen: false },
    ]);
  });
  await expect(page.getByRole("button", { name: "Inbox, 1 unread" })).toBeVisible();
  await page.getByRole("button", { name: "Inbox, 1 unread" }).click();

  await page.getByRole("button", { name: "Not you? Remove it" }).click();

  const confirm = page.getByRole("dialog", { name: /Remove "Android, linked/ });
  await confirm.getByRole("button", { name: "Remove" }).click();
  await expect.poll(() => page.evaluate(() => window.fake.devices.removing)).toEqual(["c".repeat(64)]);
});

test("after removing a device, one tap each to set your profile again and, for the admin, change the storage keys", async ({
  page,
}) => {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.evaluate(() =>
    window.fake.devices.setDevices([{ id: "a".repeat(64), platform: "Android", linked_ms: Date.UTC(2026, 10, 27) }]),
  );
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await settings.getByRole("tab", { name: "Devices" }).click();
  await settings.getByRole("button", { name: /Remove Android, linked/ }).click();
  await page
    .getByRole("dialog", { name: /Remove "Android/ })
    .getByRole("button", { name: "Remove" })
    .click();

  await expect(settings.getByText("If that device was lost")).toBeVisible();
  await expect(settings.getByRole("button", { name: "Change the storage keys" })).toBeVisible();
  await settings.getByRole("button", { name: "Set your name, picture and status again" }).click();
  await expect(settings.getByRole("tab", { name: "Profile" })).toHaveAttribute("aria-selected", "true");
  await settings.getByRole("tab", { name: "Devices" }).click();
  await settings.getByRole("button", { name: "Dismiss" }).click();
  await expect(settings.getByText("If that device was lost")).toHaveCount(0);
});

test("a new device that can't be linked ends the code with the core's words and a way to start again", async ({
  page,
}) => {
  const dialog = await openLinkDialog(page);
  await page.evaluate(() => {
    window.fake.devices.refusesNextDevice = true;
    window.fake.devices.newDeviceAsks();
  });

  const refused = dialog.getByText("This new device can't be linked: its safety code starts like a member's.");
  await expect(refused).toBeFocused();
  await expect(dialog.getByRole("img", { name: "The link code, to scan on your new device" })).toHaveCount(0);
  await expect(dialog.getByRole("button", { name: "Close" })).toBeVisible();
  await dialog.getByRole("button", { name: "New code" }).click();
  await expect(dialog.getByRole("img", { name: "The link code, to scan on your new device" })).toBeVisible();
});

test("a code that ran out is replaced at once, never left on screen", async ({ page }) => {
  const dialog = await openLinkDialog(page);
  await expect(dialog.getByRole("img", { name: "The link code, to scan on your new device" })).toBeVisible();
  const made = await page.evaluate(() => window.fake.devices.codesMade);

  await page.evaluate(() => {
    window.fake.devices.hasCodeRunOut = true;
  });

  await expect.poll(() => page.evaluate(() => window.fake.devices.codesMade)).toBe(made + 1);
  await expect(dialog.getByRole("img", { name: "The link code, to scan on your new device" })).toBeVisible();
  expect(await page.evaluate(() => window.fake.devices.hasOpenCode)).toBe(true);
});
