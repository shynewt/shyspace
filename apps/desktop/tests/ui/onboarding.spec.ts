import { expect, type Page, test } from "@playwright/test";

async function openCreate(page: Page) {
  await page.getByRole("button", { name: "Create or restore a workspace" }).click();
  await expect(page.getByRole("heading", { name: "Create a workspace" })).toBeVisible();
}

/** The form for a bucket and keys made by hand. */
async function openByHand(page: Page) {
  await openCreate(page);
  await page.getByLabel("Workspace", { exact: true }).fill("Acme");
  await page.getByLabel("Your name").fill("Ada");
  await page.getByRole("button", { name: /Use my own S3 storage/ }).click();
  await expect(page.getByRole("heading", { name: "Use your own S3 storage" })).toBeVisible();
}

async function fillBucket(page: Page, secret: string) {
  await page.getByLabel("Endpoint").fill("https://s3.example.com");
  await page.getByLabel("Bucket").fill("team");
  await page.getByLabel("Region").fill("auto");
  await page.getByLabel("Access key ID").fill("AKIDEXAMPLE");
  await page.getByLabel("Secret access key").fill(secret);
}

test.beforeEach(async ({ page }) => {
  await page.goto("?start=onboarding");
  await expect(page.getByRole("heading", { name: "Welcome to shyspace" })).toBeVisible();
});

test("starts on joining, with creating and restoring behind one button and a way back", async ({ page }) => {
  await expect(page.getByRole("radio")).toHaveCount(2);
  await expect(page.getByRole("radio", { name: "Join with an invite" })).toBeChecked();
  await expect(page.getByLabel("Invite code")).toBeFocused();

  await openCreate(page);
  await expect(page.getByRole("radio")).toHaveCount(2);
  await expect(page.getByRole("radio", { name: "Create" })).toBeChecked();
  await expect(page.getByLabel("Workspace", { exact: true })).toBeFocused();
  await page.getByRole("radio", { name: "Restore admin" }).click();
  await expect(page.getByRole("heading", { name: "Restore admin" })).toBeVisible();

  await page.getByRole("button", { name: "Back to joining" }).click();
  await expect(page.getByRole("heading", { name: "Welcome to shyspace" })).toBeVisible();
  await expect(page.getByRole("radio", { name: "Join with an invite" })).toBeChecked();
});

test("a code pasted under the wrong tab moves to the right one", async ({ page }) => {
  const linkCode = `shyl3_${"ab".repeat(30)}`;
  await page.getByLabel("Invite code").fill(linkCode);
  await expect(page.getByRole("radio", { name: "New device" })).toBeChecked();
  await expect(page.getByLabel("Link code")).toHaveValue(linkCode);

  await page.getByLabel("Link code").fill("shy5_example");
  await expect(page.getByRole("radio", { name: "Join with an invite" })).toBeChecked();
  await expect(page.getByLabel("Invite code")).toHaveValue("shy5_example");

  await page.getByRole("radio", { name: "New device" }).click();
  await expect(page.getByLabel("Link code")).toHaveValue("");
});

test("an invite you started to fill in is still there after a look at the other ways", async ({ page }) => {
  await page.getByLabel("Invite code").fill("shy5_example");
  await page.getByLabel("Your name").fill("Grace");
  await page.getByRole("radio", { name: "New device" }).click();
  await openCreate(page);
  await page.getByRole("button", { name: "Back to joining" }).click();
  await page.getByRole("radio", { name: "Join with an invite" }).click();

  await expect(page.getByLabel("Invite code")).toHaveValue("shy5_example");
  await expect(page.getByLabel("Your name")).toHaveValue("Grace");
});

for (const [font, spacing] of [
  ["the usual font", "normal"],
  ["a wider font", "0.05em"],
] as const) {
  test(`switching between the two ways to join moves nothing on the screen, in ${font}`, async ({ page }) => {
    await page.addStyleTag({ content: `* { letter-spacing: ${spacing} !important; }` });
    const other = page.getByRole("button", { name: "Create or restore a workspace" });
    const welcome = page.getByRole("heading", { name: "Welcome to shyspace" });
    const places = async () =>
      [await welcome.boundingBox(), await other.boundingBox()].map((box) => Math.round(box?.y ?? -1));
    await expect(async () => {
      const before = await places();
      await page.waitForTimeout(100);
      expect(await places()).toEqual(before);
    }).toPass();
    const joining = await places();

    await page.getByRole("radio", { name: "New device" }).click();
    await expect(page.getByLabel("Link code")).toBeVisible();

    expect(await places()).toEqual(joining);
  });
}

test("creating a workspace needs a bucket that passed the connection test", async ({ page }) => {
  await openByHand(page);
  const create = page.getByRole("button", { name: "Create workspace" });
  await fillBucket(page, "wrong-secret");
  await expect(create).toBeDisabled();

  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText(/refused these keys/)).toBeVisible();
  await expect(create).toBeDisabled();

  await page.getByLabel("Secret access key").fill("right-secret");
  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText("The bucket works")).toBeVisible();
  await create.click();

  await expect(page.getByRole("button", { name: "general", exact: true })).toBeVisible();
});

test("changing the settings after a passed test asks for a new test", async ({ page }) => {
  await openByHand(page);
  await fillBucket(page, "right-secret");
  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText("The bucket works")).toBeVisible();

  await page.getByLabel("Bucket").fill("another-bucket");
  await expect(page.getByText("Settings changed; test again.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Create workspace" })).toBeDisabled();
});

test("the workspace name and bucket settings stop at the lengths a link code's QR code allows", async ({ page }) => {
  await openCreate(page);
  await page.getByLabel("Workspace", { exact: true }).fill("a".repeat(90));
  await expect(page.getByLabel("Workspace", { exact: true })).toHaveValue("a".repeat(80));
  await page.getByLabel("Your name").fill("Ada");
  await page.getByRole("button", { name: /Use my own S3 storage/ }).click();
  const limits = { Endpoint: 270, Bucket: 63, Region: 32, "Access key ID": 128 };
  for (const [label, limit] of Object.entries(limits)) {
    await page.getByLabel(label).fill("a".repeat(limit + 10));
    await expect(page.getByLabel(label)).toHaveValue("a".repeat(limit));
  }
});

test("a look at another way to start loses nothing typed", async ({ page }) => {
  await openByHand(page);
  await page.getByLabel("Endpoint").fill("https://0123abcd.r2.cloudflarestorage.com");
  await page.getByRole("group", { name: "Members' key" }).getByLabel("Access key ID").fill("MEMBERS");
  await page.getByRole("button", { name: "Back to the names" }).click();
  await page.getByRole("button", { name: "Back to joining" }).click();
  await expect(page.getByLabel("Invite code")).toBeVisible();
  await openCreate(page);

  await expect(page.getByLabel("Workspace", { exact: true })).toHaveValue("Acme");
  await page.getByRole("button", { name: /Use my own S3 storage/ }).click();
  await expect(page.getByRole("group", { name: "Members' key" }).getByLabel("Access key ID")).toHaveValue("MEMBERS");
});

test("joining with an invite opens the workspace once approved", async ({ page }) => {
  await page.getByLabel("Invite code").fill("shy5_example");
  await page.getByLabel("Your name").fill("Grace");
  await page.getByRole("button", { name: /Ask to join/ }).click();

  await expect(page.getByText("Team")).toBeVisible();
  await expect(page.getByRole("button", { name: "general", exact: true })).toBeVisible();
});

test("a recovery kit from another version reaches the core, which says so", async ({ page }) => {
  await openCreate(page);
  await page.getByRole("radio", { name: "Restore admin" }).click();
  const restore = page.getByRole("button", { name: "Restore admin" });
  await page.getByLabel("Recovery kit").fill("hello");
  await expect(restore).toBeDisabled();

  await page.getByLabel("Recovery kit").fill("shyrec1_older");
  await restore.click();

  await expect(
    page.getByText("This recovery kit was made by an older version of shyspace. This version can't restore it."),
  ).toBeVisible();
});

test("an invite from an older version says to ask for a new one", async ({ page }) => {
  await page.getByLabel("Invite code").fill("shy3_old");
  await page.getByLabel("Your name").fill("Grace");
  await page.getByRole("button", { name: /Ask to join/ }).click();

  await expect(
    page.getByText(
      "This invite was made by an older version of shyspace. Ask for an invite from a workspace set up with this version.",
    ),
  ).toBeVisible();
});

test("a join request can be cancelled while waiting, keeping what you typed", async ({ page }) => {
  await page.evaluate(() => window.fake.holdJoins());
  await page.getByLabel("Invite code").fill("shy5_first");
  await page.getByLabel("Your name").fill("Grace");
  await page.getByRole("button", { name: /Ask to join/ }).click();
  await expect(page.getByText("Waiting for the admin…")).toBeVisible();

  await page.getByRole("button", { name: "Cancel request" }).click();

  await expect(page.getByLabel("Invite code")).toHaveValue("shy5_first");
  await expect(page.getByLabel("Your name")).toHaveValue("Grace");
  await expect(page.getByRole("alert")).toHaveCount(0);
  await page.getByLabel("Invite code").fill("shy5_second");
  await page.getByRole("button", { name: /Ask to join/ }).click();
  await page.evaluate(() => window.fake.approveJoin());
  await expect(page.getByRole("button", { name: "general", exact: true })).toBeVisible();
});

test("in the smallest window the whole form can be scrolled to, from its title to the button", async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 560 });
  await openByHand(page);
  const title = page.getByRole("heading", { name: "Use your own S3 storage" });
  await title.scrollIntoViewIfNeeded();
  await expect(title).toBeInViewport({ ratio: 1 });
  const create = page.getByRole("button", { name: "Create workspace" });
  await create.scrollIntoViewIfNeeded();
  await expect(create).toBeInViewport({ ratio: 1 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(640);
});

test("pasting a bucket's address fills the endpoint, bucket and region, and names the provider", async ({ page }) => {
  await openByHand(page);
  await page.getByLabel("Endpoint").fill("https://shyspace-shynewt.s3.fr-par.scw.cloud");
  await expect(page.getByLabel("Endpoint")).toHaveValue("https://s3.fr-par.scw.cloud");
  await expect(page.getByLabel("Bucket")).toHaveValue("shyspace-shynewt");
  await expect(page.getByLabel("Region")).toHaveValue("fr-par");
  await expect(page.getByText("Scaleway, Paris")).toBeVisible();
});

test("a recognised address never overwrites a bucket or region you typed", async ({ page }) => {
  await openByHand(page);
  await page.getByLabel("Bucket").fill("my-bucket");
  await page.getByLabel("Region").fill("custom-1");
  await page.getByLabel("Endpoint").fill("https://other.s3.eu-central-1.amazonaws.com");
  await expect(page.getByLabel("Endpoint")).toHaveValue("https://s3.eu-central-1.amazonaws.com");
  await expect(page.getByLabel("Bucket")).toHaveValue("my-bucket");
  await expect(page.getByLabel("Region")).toHaveValue("custom-1");
  await expect(page.getByText("AWS, Frankfurt")).toBeVisible();
});

test("an address it doesn't know is left as typed", async ({ page }) => {
  await openByHand(page);
  await page.getByLabel("Endpoint").fill("https://minio.example.com");
  await expect(page.getByLabel("Endpoint")).toHaveValue("https://minio.example.com");
  await expect(page.getByLabel("Region")).toHaveValue("us-east-1");
  await expect(page.getByText("Or paste your bucket's address")).toBeVisible();
});

test("on Cloudflare R2 a workspace starts with two keys, and one that can write is refused", async ({ page }) => {
  await openByHand(page);
  // The key first: recognising the address keeps it, as the main key.
  await page.getByLabel("Access key ID").fill("MAIN");
  await page.getByLabel("Secret access key").fill("main-secret");
  await page.getByLabel("Endpoint").pressSequentially("https://0123abcd.eu.r2.cloudflarestorage.com/team");
  await page.getByLabel("Region").focus();

  await expect(page.getByLabel("Endpoint")).toHaveValue("https://0123abcd.eu.r2.cloudflarestorage.com");
  await expect(page.getByLabel("Bucket")).toHaveValue("team");
  await expect(page.getByLabel("Region")).toHaveValue("auto");
  const mainKey = page.getByRole("group", { name: "Main key" });
  await expect(mainKey).toHaveAccessibleDescription("Object Read & Write. Stays on your own devices.");
  await expect(mainKey.getByLabel("Access key ID")).toHaveValue("MAIN");
  await expect(mainKey.getByLabel("Secret access key")).toHaveValue("main-secret");

  const test = page.getByRole("button", { name: "Test connection" });
  await expect(test).toBeDisabled();
  const membersKey = page.getByRole("group", { name: "Members' key" });
  await membersKey.getByLabel("Access key ID").fill("MEMBERS");
  await membersKey.getByLabel("Secret access key").fill("read-write-secret");
  await test.click();
  await expect(page.getByText("make one with “Object Read only” permission")).toBeVisible();
  await membersKey.getByLabel("Secret access key").fill("members-secret");
  await test.click();
  await expect(page.getByText("The bucket works")).toBeVisible();
  await page.getByRole("button", { name: "Create workspace" }).click();

  await expect(page.getByLabel("Message #general")).toBeVisible();
  await page.keyboard.press("Control+,");
  const settings = page.getByRole("dialog", { name: "Settings" });
  await settings.getByRole("tab", { name: /^Storage/ }).click();
  await expect(settings).toContainText("Each device has its own access.");
  await expect(settings.getByRole("list", { name: "Storage keys" })).toContainText("MEMBERS");
});

test("joining says where an invite comes from", async ({ page }) => {
  await page.goto("?start=onboarding");

  await expect(page.getByLabel("Invite code")).toHaveAccessibleDescription(
    "No invite? Ask the person who runs the workspace.",
  );
});
