import { expect, type Page, test } from "@playwright/test";
import { openedLinks, recordOpenedLinks } from "./support";

const CODE = `cfat_${"aB3".repeat(12)}`;

const steps = (page: Page) => page.getByRole("list", { name: "Setup steps" }).getByRole("listitem");

async function openCode(page: Page) {
  await page.getByRole("button", { name: /Set up Cloudflare for me/ }).click();
  await expect(page.getByRole("heading", { name: "Set up with Cloudflare" })).toBeVisible();
}

async function pasteCode(page: Page) {
  await openCode(page);
  await page.getByLabel("Code from Cloudflare").fill(CODE);
  await page.getByRole("button", { name: "Create workspace" }).click();
}

test.beforeEach(async ({ page }) => {
  await page.goto("?start=onboarding");
  await page.getByRole("button", { name: "Create or restore a workspace" }).click();
  await page.getByLabel("Workspace", { exact: true }).fill("Acme");
  await page.getByLabel("Your name").fill("Ada");
});

test("one code from Cloudflare sets everything up and opens the workspace", async ({ page }) => {
  await page.evaluate(() => {
    window.fake.cloudflare.holdsAt = "make_keys";
  });
  await pasteCode(page);

  await expect(page.getByRole("heading", { name: "Setting up Acme" })).toBeVisible();
  await expect(steps(page)).toHaveText([
    "Make the code expire in an hour (done)",
    "Create the storage in the EU (done)",
    "Make the keys (in progress)",
    "Protect messages from being deleted (not started)",
    "Create Acme (not started)",
    "Delete the code (not started)",
  ]);
  await page.evaluate(() => window.fake.cloudflare.goOn());

  await expect(page.getByRole("heading", { name: "Acme is ready" })).toBeFocused();
  await expect(page.getByText("The code is deleted.")).toBeVisible();
  await page.getByRole("button", { name: "Open Acme" }).click();
  await expect(page.getByLabel("Message #general")).toBeVisible();
});

test("choosing storage says that any S3-compatible provider works", async ({ page }) => {
  const own = page.getByRole("button", { name: /Use my own S3 storage/ });
  await expect(own).toContainText("any S3-compatible provider");
  await own.click();

  await page.getByLabel("Endpoint").fill("https://team.s3.fr-par.scw.cloud");
  await expect(page.getByText("Scaleway, Paris")).toBeVisible();
});

test("the ways to set up wait for both names", async ({ page }) => {
  await page.getByLabel("Your name").fill(" ");

  await expect(page.getByRole("button", { name: /Set up Cloudflare for me/ })).toBeDisabled();
  await expect(page.getByRole("button", { name: /Use my own S3 storage/ })).toBeDisabled();
  await expect(page.getByText("Fill in both names first.")).toBeVisible();
});

test("the code screen says what the code could do, and opens Cloudflare's page filled in", async ({ page }) => {
  await recordOpenedLinks(page);
  await openCode(page);

  await expect(page.getByText(/could take over your Cloudflare account/)).toBeVisible();
  await expect(page.getByLabel("Code from Cloudflare")).toHaveAccessibleDescription(/could take over/);
  await page.getByRole("button", { name: "Open Cloudflare" }).click();

  const [opened] = await openedLinks(page);
  const url = new URL(opened);
  expect(url.host).toBe("dash.cloudflare.com");
  expect(url.searchParams.get("to")).toBe("/:account/api-tokens");
  expect(url.searchParams.get("name")).toBe("shyspace setup");
  expect(JSON.parse(url.searchParams.get("permissionGroupKeys") ?? "")).toEqual([
    { key: "workers_r2", type: "edit" },
    { key: "account_api_tokens", type: "edit" },
  ]);
});

test("something that isn't a code is explained and can't be sent, and the code stays hidden", async ({ page }) => {
  await openCode(page);
  const field = page.getByLabel("Code from Cloudflare");
  await expect(field).toHaveAttribute("type", "password");

  await field.fill("hello");

  await expect(page.getByText("That doesn't look right. The code starts with cfat_.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Create workspace" })).toBeDisabled();
});

test("the data can be kept anywhere instead of in the EU", async ({ page }) => {
  await openCode(page);
  await expect(page.getByRole("radio", { name: "European Union" })).toBeChecked();
  await page.getByRole("radio", { name: "Anywhere" }).click();
  await page.getByLabel("Code from Cloudflare").fill(CODE);
  await page.getByRole("button", { name: "Create workspace" }).click();

  await expect(page.getByRole("heading", { name: "Acme is ready" })).toBeVisible();
  expect(await page.evaluate(() => window.fake.cloudflare.place)).toBe("anywhere");
});

test("a step that fails says why and goes on with Try again", async ({ page }) => {
  await page.evaluate(() => {
    window.fake.cloudflare.failsAt = {
      step: "make_storage",
      message: "R2 isn't turned on in your Cloudflare account. Turn it on, then try again.",
    };
  });
  await pasteCode(page);

  await expect(page.getByRole("heading", { name: "Something went wrong" })).toBeVisible();
  await expect(page.getByRole("alert")).toHaveText(/R2 isn't turned on/);
  await expect(page.getByRole("link", { name: "Open R2 in Cloudflare" })).toBeVisible();
  await expect(steps(page).nth(1)).toHaveText("Create the storage in the EU (failed)");
  await page.getByRole("button", { name: "Try again" }).click();

  await expect(page.getByRole("heading", { name: "Acme is ready" })).toBeVisible();
});

test("cancelling a failed setup goes back with the names kept, and says when it couldn't remove everything", async ({
  page,
}) => {
  await page.evaluate(() => {
    window.fake.cloudflare.failsAt = { step: "make_keys", message: "Cloudflare didn't answer." };
    window.fake.cloudflare.cancelFails = "shyspace couldn't remove everything.";
  });
  await pasteCode(page);

  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByText("shyspace couldn't remove everything.")).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();

  await expect(page.getByLabel("Workspace", { exact: true })).toHaveValue("Acme");
  await expect(page.getByText("Did you already make a code?")).toHaveCount(0);
});

test("a code that may be left at Cloudflare is pointed out", async ({ page }) => {
  await recordOpenedLinks(page);
  await openCode(page);
  await page.getByRole("button", { name: "Back to the names" }).click();
  await expect(page.getByText("Did you already make a code?")).toHaveCount(0);

  await openCode(page);
  await page.getByRole("button", { name: "Open Cloudflare" }).click();
  await page.getByRole("button", { name: "Back to the names" }).click();
  await expect(page.getByText("Did you already make a code?")).toBeVisible();
  await page.getByRole("button", { name: /Use my own S3 storage/ }).click();
  await expect(page.getByText("Did you already make a code?")).toBeVisible();
});

test("cancelling before Cloudflare answered points out the code too", async ({ page }) => {
  await page.evaluate(() => {
    window.fake.cloudflare.failsAt = { step: "limit_code", message: "Cloudflare didn't answer." };
  });
  await pasteCode(page);
  await page.getByRole("button", { name: "Cancel" }).click();

  await expect(page.getByText("Did you already make a code?")).toBeVisible();
});

test("a code that couldn't be deleted is said on the last screen", async ({ page }) => {
  await page.evaluate(() => {
    window.fake.cloudflare.canDeleteCode = false;
  });
  await pasteCode(page);

  await expect(page.getByRole("heading", { name: "Acme is ready" })).toBeVisible();
  await expect(page.getByText("The code isn't deleted yet")).toBeVisible();
  await expect(page.getByText("The code is deleted.")).toHaveCount(0);
});

test("in the smallest window every part of the code screen can be reached", async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 560 });
  await openCode(page);
  for (const part of [
    page.getByRole("heading", { name: "Set up with Cloudflare" }),
    page.getByRole("button", { name: "Create workspace" }),
  ]) {
    await part.scrollIntoViewIfNeeded();
    await expect(part).toBeInViewport({ ratio: 1 });
  }
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(640);
});
