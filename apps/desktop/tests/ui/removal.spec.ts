import { expect, type Page, test } from "@playwright/test";
import { failWith } from "./support";

declare global {
  interface Window {
    /** The workspace each `channels` was asked of, once a test starts recording. */
    channelLoads?: (string | null)[];
    /** Lets a `reopen_workspace` held by a test go on. */
    finishReopening?: () => void;
  }
}

const DELETED = "shyspace deleted the workspace from this device.";

function rail(page: Page) {
  return page.getByRole("navigation", { name: "Workspaces" });
}

function railIcon(page: Page, name: string) {
  return rail(page).getByRole("button", { name: new RegExp(`^${name}`) });
}

/** The menu named after the shown workspace, which only its shell has. */
function workspaceMenu(page: Page, name: string) {
  return page.getByRole("button", { name, exact: true }).and(page.locator("[aria-haspopup='menu']"));
}

function removedNotice(page: Page, name: string) {
  return page.getByRole("dialog", { name: `You were removed from ${name}` });
}

function lockedTitle(page: Page, name = "Acme") {
  return page.getByRole("heading", { name: `This device may have been removed from ${name}` });
}

async function openApp(page: Page) {
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
}

/** A second workspace, "Team", on this device; returns its id. */
async function addTeam(page: Page): Promise<string> {
  const id = await page.evaluate(() => window.fake.workspaces.add("Team"));
  await expect(rail(page)).toBeVisible();
  return id;
}

function lastViewKeys(page: Page) {
  return page.evaluate(() => Object.keys(localStorage).filter((key) => key.startsWith("shyspace.lastView.")));
}

test.describe("a workspace the admin removed you from", () => {
  test("is deleted while you look at it: the next one shows, with a notice you close with OK", async ({ page }) => {
    await openApp(page);
    await addTeam(page);
    const acme = await page.evaluate(() => window.fake.session?.workspace_id);
    await expect.poll(() => lastViewKeys(page)).toContain(`shyspace.lastView.${acme}`);

    await page.evaluate(() => window.fake.removal.removeMe());

    await expect(removedNotice(page, "Acme")).toContainText(DELETED);
    await expect(removedNotice(page, "Acme")).not.toContainText("other devices");
    await expect(page.getByRole("button", { name: "Keep reading" })).toHaveCount(0);
    await removedNotice(page, "Acme").getByRole("button", { name: "OK" }).click();
    await expect(removedNotice(page, "Acme")).toHaveCount(0);
    await expect(workspaceMenu(page, "Team")).toBeVisible();
    await expect(page.getByLabel("Message #general")).toBeVisible();
    await expect(rail(page)).toHaveCount(0);
    expect(await page.evaluate(() => window.fake.handle("removal_notes", undefined))).toEqual([]);
    expect(await lastViewKeys(page)).not.toContain(`shyspace.lastView.${acme}`);
  });

  test("that was the only one leaves you where you can join another", async ({ page }) => {
    await openApp(page);

    await page.evaluate(() => window.fake.removal.removeMe());
    await removedNotice(page, "Acme").getByRole("button", { name: "OK" }).click();

    await expect(page.getByRole("radio", { name: "Join" })).toBeVisible();
  });

  test("shows that it's being deleted meanwhile, with nothing in it left to see or open", async ({ page }) => {
    await openApp(page);
    await addTeam(page);
    await page.evaluate(() => {
      window.fake.removal.holdErase = true;
      window.fake.removal.removeMe();
    });

    await expect(page.getByText("Deleting Acme from this device…")).toBeVisible();
    await expect(page.getByText("general")).toHaveCount(0);
    await page.keyboard.press("Control+k");
    await expect(page.getByRole("dialog")).toHaveCount(0);

    await page.evaluate(() => window.fake.removal.finishErase());
    await expect(removedNotice(page, "Acme")).toBeVisible();
    await expect(page.getByText("Deleting Acme from this device…")).toHaveCount(0);
    await expect(page.getByText("general").first()).toBeVisible();
  });

  test("in the background goes from the rail with the same notice, and what you were doing stays", async ({ page }) => {
    await openApp(page);
    const team = await addTeam(page);
    await page.getByLabel("Message #general").fill("Half a thought");

    await page.evaluate((id) => window.fake.removal.removeMe(id), team);

    await removedNotice(page, "Team").getByRole("button", { name: "OK" }).click();
    await expect(rail(page)).toHaveCount(0);
    await expect(workspaceMenu(page, "Acme")).toBeVisible();
    await expect(page.getByLabel("Message #general")).toHaveText("Half a thought");
  });

  test("while adding another keeps what you typed there, with a way back to the next one", async ({ page }) => {
    await openApp(page);
    await addTeam(page);
    await rail(page).getByRole("button", { name: "Add a workspace" }).click();
    await page.getByRole("radio", { name: "Join" }).click();
    await page.getByLabel("Invite code").fill("shy5_an-invite");

    await page.evaluate(() => window.fake.removal.removeMe());
    await removedNotice(page, "Acme").getByRole("button", { name: "OK" }).click();

    await expect(page.getByLabel("Invite code")).toHaveValue("shy5_an-invite");
    await page.getByRole("button", { name: "Back to Team" }).click();
    await expect(workspaceMenu(page, "Team")).toBeVisible();
  });
});

test("a device removed alone says your other devices still have the workspace", async ({ page }) => {
  await openApp(page);

  await page.evaluate(() => window.fake.removal.removeThisDevice());

  await expect(page.getByRole("dialog", { name: "This device was removed from Acme" })).toContainText(
    `${DELETED} Your other devices still have it.`,
  );
});

test("a removal followed just before the app closed is said at the next start, until it's dismissed", async ({
  page,
}) => {
  await page.addInitScript(() => {
    window.prepareFake = (fake) => fake.removal.noteErased("0123456789abcdef", "Design", false);
  });
  await openApp(page);
  await expect(removedNotice(page, "Design")).toBeVisible();

  await page.reload();
  await expect(removedNotice(page, "Design")).toBeVisible();
});

test("several workspaces deleted are said one after another", async ({ page }) => {
  await openApp(page);
  const team = await addTeam(page);
  await page.evaluate((id) => {
    window.fake.removal.removeMe(id);
    window.fake.removal.removeThisDevice();
  }, team);

  await expect(page.getByRole("dialog")).toHaveCount(1);
  await removedNotice(page, "Team").getByRole("button", { name: "OK" }).click();
  await page
    .getByRole("dialog", { name: "This device was removed from Acme" })
    .getByRole("button", { name: "OK" })
    .click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("the notice waits for its button or Escape: typing or a click meant for what it covers keeps it", async ({
  page,
}) => {
  await openApp(page);
  const team = await addTeam(page);
  await page.getByLabel("Message #general").focus();
  await page.evaluate((id) => window.fake.removal.removeMe(id), team);
  const notice = removedNotice(page, "Team");
  await expect(notice).toBeVisible();

  await page.keyboard.press("Enter");
  await page.keyboard.press("Space");
  await page.mouse.click(5, 400);
  await expect(notice).toBeVisible();

  await page.keyboard.press("Escape");
  await expect(notice).toHaveCount(0);
  await expect(page.getByLabel("Message #general")).toBeFocused();
});

test("a deletion that fails says so and when it's tried again", async ({ page }) => {
  await openApp(page);
  await addTeam(page);
  await page.evaluate(() => {
    window.fake.removal.eraseFails = "couldn't delete the marker: permission denied";
    window.fake.removal.removeMe();
  });

  await expect(
    page.getByText(
      "Couldn't finish deleting a workspace this device was removed from: couldn't delete the marker: permission denied. shyspace tries again when it next starts.",
    ),
  ).toBeVisible();
  await removedNotice(page, "Acme").getByRole("button", { name: "OK" }).click();
  await expect(workspaceMenu(page, "Team")).toBeVisible();
});

test("a reminder on screen from a workspace that's gone goes with it", async ({ page }) => {
  await openApp(page);
  await addTeam(page);
  await page.evaluate(() => {
    const grace = window.fake.addMember("Grace");
    window.fake.receiveMessage(grace, "general", "The launch date is Friday");
  });
  await page.evaluate(() => {
    const id = window.fake.messageWithText("The launch date is Friday");
    window.fake.handle("save_for_later", { item: id, remindMs: Date.now() - 1 });
  });
  await expect(page.getByText("Reminder: The launch date is Friday")).toBeVisible();

  await page.evaluate(() => window.fake.removal.removeMe());

  await expect(removedNotice(page, "Acme")).toBeVisible();
  await expect(page.getByText("Reminder: The launch date is Friday")).toHaveCount(0);
});

test.describe("a workspace this device may have been removed from", () => {
  test.beforeEach(async ({ page }) => {
    await openApp(page);
    await page.evaluate(() => {
      const grace = window.fake.addMember("Grace");
      window.fake.receiveMessage(grace, "general", "The launch date is Friday");
      window.fake.workspaces.add("Team");
    });
    await expect(page.getByText("The launch date is Friday")).toBeVisible();
    await page.evaluate(() => window.fake.removal.lock());
    await expect(lockedTitle(page)).toBeVisible();
  });

  test("shows nothing of what's in it, and why", async ({ page }) => {
    await expect(page.getByText("Its content is hidden until that's clear.")).toContainText(
      "If this is a mistake, or the storage key just changed, ask the workspace admin.",
    );
    await expect(page.getByText("The launch date is Friday")).toHaveCount(0);
    await expect(page.getByText("general")).toHaveCount(0);
    await expect(page.getByText("Grace")).toHaveCount(0);
    await expect(page.getByRole("navigation", { name: "Workspace", exact: true })).toHaveCount(0);
  });

  test("opens from no shortcut", async ({ page }) => {
    for (const shortcut of [
      "Control+k",
      "Control+,",
      "Control+/",
      "Control+Shift+a",
      "Control+Shift+d",
      "Alt+ArrowDown",
      "Control+Shift+h",
    ]) {
      await page.keyboard.press(shortcut);
    }
    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(lockedTitle(page)).toBeVisible();
    await expect(page.getByText("The launch date is Friday")).toHaveCount(0);
  });

  test("leaves the rail and its keys working", async ({ page }) => {
    await expect(railIcon(page, "Acme")).toHaveAttribute("aria-current", "page");
    await page.keyboard.press("Control+2");
    await expect(workspaceMenu(page, "Team")).toBeVisible();
    await railIcon(page, "Acme").click();
    await expect(lockedTitle(page)).toBeVisible();
    await expect(page.getByText("The launch date is Friday")).toHaveCount(0);
  });

  test("stays hidden after a restart, without showing what's in it first", async ({ page }) => {
    await page.addInitScript(() => {
      window.prepareFake = (fake) => {
        fake.receiveMessage(fake.addMember("Grace"), "general", "The launch date is Friday");
        fake.removal.lock();
        const answer = fake.handle.bind(fake);
        window.channelLoads = [];
        fake.handle = (command, args) => {
          if (command === "channels") window.channelLoads?.push(fake.session?.workspace_id ?? null);
          return answer(command, args);
        };
      };
    });
    await page.reload();

    await expect(lockedTitle(page)).toBeVisible();
    expect(await page.evaluate(() => window.channelLoads)).toEqual([]);
  });

  test("shows what's in it again once a check finds this device still in", async ({ page }) => {
    await page.evaluate(() => {
      window.fake.removal.nextCheck = "held";
    });
    const checkAgain = page.getByRole("button", { name: "Check again" });
    await checkAgain.click();
    await expect(checkAgain).toBeDisabled();
    await expect(checkAgain.getByRole("status", { name: "Loading" })).toBeVisible();

    await page.evaluate(() => window.fake.removal.finishCheck("accepted"));

    await expect(page.getByText("The launch date is Friday")).toBeVisible();
    await expect(lockedTitle(page)).toHaveCount(0);
    expect(await page.evaluate(() => window.fake.session?.workspace_name)).toBe("Acme");
  });

  test("says when a check still finds this device turned away", async ({ page }) => {
    await expect(page.getByText("This device still isn't accepted.")).toHaveCount(0);
    await page.getByRole("button", { name: "Check again" }).click();
    await expect(page.getByText("This device still isn't accepted.")).toBeVisible();
    await expect(page.getByRole("button", { name: "Check again" })).toBeEnabled();
  });

  test("says when it couldn't be checked, or opened again", async ({ page }) => {
    await page.evaluate(() => {
      window.fake.removal.nextCheck = "unreachable";
    });
    await page.getByRole("button", { name: "Check again" }).click();
    await expect(page.getByText("shyspace couldn't check yet. It keeps trying while it's open.")).toBeVisible();

    await page.evaluate(() => {
      window.fake.removal.reopenFails = "Acme is already open in another shyspace window";
    });
    await page.getByRole("button", { name: "Check again" }).click();
    await expect(page.getByRole("alert")).toHaveText("Acme is already open in another shyspace window");
    await expect(page.getByRole("button", { name: "Check again" })).toBeEnabled();
  });

  test("doesn't take over from the workspace you went to while it was checked", async ({ page }) => {
    const acme = await page.evaluate(() => {
      const answer = window.fake.handle.bind(window.fake);
      window.fake.handle = (command, args) => {
        if (command !== "reopen_workspace") return answer(command, args);
        return new Promise((resolve) => {
          window.finishReopening = () => resolve(answer(command, args));
        });
      };
      window.fake.removal.nextCheck = "accepted";
      return window.fake.session?.workspace_id ?? "";
    });
    await page.getByRole("button", { name: "Check again" }).click();
    await page.keyboard.press("Control+2");
    await expect(workspaceMenu(page, "Team")).toBeVisible();

    await page.evaluate(() => window.finishReopening?.());

    await expect.poll(() => page.evaluate((id) => window.fake.removal.isLocked(id), acme)).toBe(false);
    expect(await page.evaluate(() => window.fake.session?.workspace_name)).toBe("Team");
    await expect(workspaceMenu(page, "Team")).toBeVisible();
  });

  test("can be deleted from this device, after asking", async ({ page }) => {
    await page.getByRole("button", { name: "Delete from this device…" }).click();
    const confirm = page.getByRole("dialog", { name: "Delete Acme from this device?" });
    await expect(confirm).toContainText("you'll need a new invite, or to link this device from another of yours");
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect(lockedTitle(page)).toBeVisible();

    await page.getByRole("button", { name: "Delete from this device…" }).click();
    await confirm.getByRole("button", { name: "Delete", exact: true }).click();

    await expect(workspaceMenu(page, "Team")).toBeVisible();
    await expect(rail(page)).toHaveCount(0);
  });

  test("is deleted, with its notice, once the admin's removal arrives", async ({ page }) => {
    await page.evaluate(() => window.fake.removal.removeMe());
    await expect(removedNotice(page, "Acme")).toBeVisible();
    await expect(lockedTitle(page)).toHaveCount(0);
  });
});

test("a notification clicked after its workspace was hidden opens nothing until the workspace shows again", async ({
  page,
}) => {
  await openApp(page);
  const team = await addTeam(page);
  await page.evaluate((id) => window.fake.alertFrom(id, "Grace", "design", "The mockups are up"), team);
  await expect.poll(() => page.evaluate(() => window.fake.alertsShown.length)).toBe(1);
  await page.evaluate((id) => window.fake.removal.lock(id), team);

  await page.evaluate(() => window.fake.clickAlert(0));

  await expect(lockedTitle(page, "Team")).toBeVisible();
  await expect(page.getByLabel("Message #general")).toHaveCount(0);
});

test("a workspace hidden while you add another doesn't show what's in it on the way back", async ({ page }) => {
  await openApp(page);
  await addTeam(page);
  await rail(page).getByRole("button", { name: "Add a workspace" }).click();
  await page.evaluate(() => {
    window.fake.removal.lock();
    const answer = window.fake.handle.bind(window.fake);
    window.channelLoads = [];
    window.fake.handle = (command, args) => {
      if (command === "channels") window.channelLoads?.push(window.fake.session?.workspace_id ?? null);
      return answer(command, args);
    };
  });

  await page.getByRole("button", { name: "Back to Acme" }).click();

  await expect(lockedTitle(page)).toBeVisible();
  expect(await page.evaluate(() => window.channelLoads)).toEqual([]);
});

test("a notice that couldn't be forgotten still closes, and says why", async ({ page }) => {
  await page.addInitScript(() => {
    window.prepareFake = (fake) => fake.removal.noteErased("0123456789abcdef", "Design", false);
  });
  await openApp(page);
  await failWith(page, "dismiss_removal_note", "couldn't save this device's settings");

  await removedNotice(page, "Design").getByRole("button", { name: "OK" }).click();

  await expect(removedNotice(page, "Design")).toHaveCount(0);
  await expect(page.getByRole("alert")).toHaveText("couldn't save this device's settings");
});
