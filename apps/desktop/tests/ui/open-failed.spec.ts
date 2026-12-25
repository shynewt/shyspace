import { expect, type Page, test } from "@playwright/test";
import type { StoreVersion } from "../../src/lib/api";

const OLDER =
  "This workspace was made by an older version of shyspace, which this version can't open. Remove it from this device and set it up again.";
const NEWER = "This workspace was opened by a newer version of shyspace. Update shyspace to open it.";
const DIFFERENT =
  "This workspace was made by a different version of shyspace. Update shyspace; if it still won't open, remove it from this device and set it up again.";
const LOCKED = "it's already open in another shyspace window";

const rail = (page: Page) => page.getByRole("navigation", { name: "Workspaces" });

/** Acme open, beside "Old Team", which won't open for `reason`; returns Old Team's id. */
async function openBesideOneThatWontOpen(
  page: Page,
  reason: string,
  storeVersion: StoreVersion | null,
  readyUpdate: string | null = null,
): Promise<string> {
  await page.addInitScript((update) => {
    window.prepareFake = (fake) => {
      fake.readyUpdate = update;
    };
  }, readyUpdate);
  await page.goto("");
  await expect(page.getByLabel("Message #general")).toBeVisible();
  return page.evaluate(([why, version]) => window.fake.workspaces.addUnopened("Old Team", why, version), [
    reason,
    storeVersion,
  ] as const);
}

/** Nothing opens: Acme, the only workspace, won't, for `reason`. */
async function openWhereNothingOpens(page: Page, reason: string, storeVersion: StoreVersion | null) {
  await page.addInitScript(
    ([why, version]) => {
      window.prepareFake = (fake) => {
        const session = fake.session;
        if (!session) throw new Error("the fake starts with a workspace");
        fake.workspaces.failToOpen(session.workspace_id, why, version);
      };
    },
    [reason, storeVersion] as const,
  );
  await page.goto("");
}

test("a workspace that won't open says why, instead of offering to start over", async ({ page }) => {
  await page.addInitScript(() => {
    window.prepareFake = (fake) => {
      fake.sessionFailure = "couldn't open your workspace: it's already open in another shyspace window";
    };
  });
  await page.goto("");

  await expect(page.getByRole("heading", { name: "shyspace couldn't open your workspace" })).toBeVisible();
  await expect(page.getByText("it's already open in another shyspace window")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Welcome to shyspace" })).toHaveCount(0);

  await page.evaluate(() => {
    window.fake.sessionFailure = null;
  });
  await page.getByRole("button", { name: "Try again" }).click();

  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("a workspace that keeps failing still leaves a way to set up another", async ({ page }) => {
  await page.addInitScript(() => {
    window.prepareFake = (fake) => {
      fake.sessionFailure = "couldn't open your workspace: this workspace was made by a different build";
    };
  });
  await page.goto("");
  await expect(page.getByText("won't work while it's still on this device")).toBeVisible();

  await page.getByRole("button", { name: "Set up another workspace" }).click();
  await expect(page.getByRole("heading", { name: "Add a workspace" })).toBeVisible();
  await page.getByRole("button", { name: "Back" }).click();
  await expect(page.getByText("this workspace was made by a different build")).toBeVisible();

  await page.getByRole("button", { name: "Set up another workspace" }).click();
  await page.getByRole("button", { name: "Create or restore a workspace" }).click();
  await page.getByLabel("Workspace", { exact: true }).fill("Acme");
  await page.getByLabel("Your name").fill("Ada");
  await page.getByRole("button", { name: /Use my own S3 storage/ }).click();
  await page.getByLabel("Endpoint").fill("https://s3.example.com");
  await page.getByLabel("Bucket").fill("team");
  await page.getByLabel("Region").fill("auto");
  await page.getByLabel("Access key ID").fill("AKIDEXAMPLE");
  await page.getByLabel("Secret access key").fill("right-secret");
  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText("The bucket works")).toBeVisible();
  await page.getByRole("button", { name: "Create workspace" }).click();

  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("when the list of workspaces can't be read, the screen still says why and tries again", async ({ page }) => {
  const unreadable = "reading /home/ada/.local/share/shyspace: Permission denied (os error 13)";
  await page.addInitScript((reason) => {
    window.prepareFake = (fake) => {
      fake.workspaces.listFails = reason;
    };
  }, unreadable);
  await page.goto("");

  await expect(page.getByRole("heading", { name: "shyspace couldn't open your workspace" })).toBeVisible();
  await expect(page.getByRole("main").getByText(unreadable)).toBeVisible();
  await expect(page.getByRole("alert"), "said once, on the screen").toHaveCount(0);
  // It writes to the folder that can't be read.
  await expect(page.getByRole("button", { name: "Set up another workspace" })).toHaveCount(0);

  await page.evaluate(() => {
    window.fake.workspaces.listFails = null;
  });
  await page.getByRole("button", { name: "Try again" }).click();

  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("an unreadable list shows why opening failed now, not why it failed before", async ({ page }) => {
  const unreadable = "reading /home/ada/.local/share/shyspace: Permission denied (os error 13)";
  await page.addInitScript(
    ([reason, before]) => {
      window.prepareFake = (fake) => {
        const session = fake.session;
        if (!session) throw new Error("the fake starts with a workspace");
        fake.workspaces.failToOpen(session.workspace_id, before, null);
        fake.workspaces.listFails = reason;
      };
    },
    [unreadable, LOCKED] as const,
  );
  await page.goto("");

  await expect(page.getByRole("main").getByText(unreadable)).toBeVisible();
  await expect(page.getByText(LOCKED)).toHaveCount(0);
});

test("another error reading the list is still reported", async ({ page }) => {
  const otherError = "the device settings can't be read: expected value at line 1 column 1";
  await page.addInitScript((listError) => {
    window.prepareFake = (fake) => {
      fake.sessionFailure = "couldn't open your workspace: it's already open in another shyspace window";
      fake.workspaces.listFails = listError;
    };
  }, otherError);
  await page.goto("");

  await expect(page.getByRole("heading", { name: "shyspace couldn't open your workspace" })).toBeVisible();
  await expect(page.getByRole("main").getByText(LOCKED)).toBeVisible();
  await expect(page.getByRole("alert").getByText(otherError)).toBeVisible();
});

test("a workspace that won't open can be removed from this device, after a yes that names it", async ({ page }) => {
  await openWhereNothingOpens(page, DIFFERENT, "different");

  await expect(page.getByRole("heading", { name: "shyspace couldn't open Acme" })).toBeVisible();
  await expect(page.getByText(DIFFERENT)).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await page.getByRole("button", { name: "Remove Acme from this device" }).click();
  const confirm = page.getByRole("dialog", { name: "Remove Acme from this device?" });
  await expect(confirm.getByText("Everyone else keeps it")).toBeVisible();
  await confirm.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("heading", { name: "shyspace couldn't open Acme" })).toBeVisible();

  await page.getByRole("button", { name: "Remove Acme from this device" }).click();
  await page
    .getByRole("dialog", { name: "Remove Acme from this device?" })
    .getByRole("button", { name: "Remove" })
    .click();

  await expect(page.getByRole("heading", { name: "Welcome to shyspace" })).toBeVisible();
});

test("when nothing opens, a workspace an older version made offers only removing it", async ({ page }) => {
  await openWhereNothingOpens(page, OLDER, "older");

  await expect(page.getByRole("heading", { name: "shyspace couldn't open Acme" })).toBeVisible();
  await expect(page.getByText(OLDER)).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await page.getByRole("button", { name: "Remove Acme from this device" }).click();
  await page
    .getByRole("dialog", { name: "Remove Acme from this device?" })
    .getByRole("button", { name: "Remove" })
    .click();

  await expect(page.getByRole("heading", { name: "Welcome to shyspace" })).toBeVisible();
});

test("a workspace that won't open is marked in the rail and shows why, with a way back", async ({ page }) => {
  await openBesideOneThatWontOpen(page, LOCKED, null);
  const oldTeam = rail(page).getByRole("button", { name: "Old Team, won't open" });

  await oldTeam.click();
  await expect(page.getByRole("heading", { name: "shyspace couldn't open Old Team" })).toBeVisible();
  await expect(page.getByText(LOCKED)).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Remove Old Team from this device" })).toBeVisible();
  await expect(oldTeam).toHaveAttribute("aria-current", "page");
  await page.getByRole("button", { name: "Back to Acme" }).click();
  await expect(page.getByLabel("Message #general")).toBeVisible();

  await oldTeam.click();
  await expect(page.getByRole("heading", { name: "shyspace couldn't open Old Team" })).toBeVisible();
  await rail(page).getByRole("button", { name: "Acme", exact: true }).click();
  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("trying again says why it still won't open, and opens it once that has passed", async ({ page }) => {
  const oldTeam = await openBesideOneThatWontOpen(page, LOCKED, null);
  await rail(page).getByRole("button", { name: "Old Team, won't open" }).click();

  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByRole("heading", { name: "shyspace couldn't open Old Team" })).toBeVisible();
  await expect(page.getByText(LOCKED)).toHaveCount(1);

  await page.evaluate((id) => window.fake.workspaces.openAgain(id), oldTeam);
  await page.getByRole("button", { name: "Try again" }).click();
  await expect(page.getByLabel("Message #general")).toBeVisible();
  await expect(rail(page).getByRole("button", { name: "Old Team", exact: true })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("a workspace an older version made offers only removing it, then goes back", async ({ page }) => {
  await openBesideOneThatWontOpen(page, OLDER, "older");
  await rail(page).getByRole("button", { name: "Old Team, won't open" }).click();

  await expect(page.getByText(OLDER)).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await page.getByRole("button", { name: "Remove Old Team from this device" }).click();
  await page
    .getByRole("dialog", { name: "Remove Old Team from this device?" })
    .getByRole("button", { name: "Remove" })
    .click();

  await expect(page.getByLabel("Message #general")).toBeVisible();
  await expect(rail(page)).toHaveCount(0);
});

test("a workspace a newer version opened asks for an update, with nothing else to try", async ({ page }) => {
  await openBesideOneThatWontOpen(page, NEWER, "newer");
  await rail(page).getByRole("button", { name: "Old Team, won't open" }).click();

  await expect(page.getByText(NEWER)).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /Remove/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: /Restart/ })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Back to Acme" })).toBeVisible();
});

test("a workspace a newer version opened, with an update ready, restarts into it", async ({ page }) => {
  await openBesideOneThatWontOpen(page, NEWER, "newer", "0.1.7");
  await rail(page).getByRole("button", { name: "Old Team, won't open" }).click();

  await page.getByRole("button", { name: "Restart to update to shyspace 0.1.7" }).click();

  await expect.poll(() => page.evaluate(() => window.fake.restartedInto)).toBe("0.1.7");
});
