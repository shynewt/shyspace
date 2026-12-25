---
title: Cloudflare R2
summary: Our recommendation. Each device can only write its own files, messages can be locked, and downloads are free. Setup takes a minute, or 15 by hand.
---

R2 is Cloudflare's storage, and the one we recommend. It's the only provider where Shyspace can give every device its own access: a device can write its own files and nobody else's, and someone you remove loses that within seven days, without you changing any key.

R2 can also lock your workspace's messages so that nobody can delete or replace them, not even with the bucket's keys. It can't keep old versions, though, so a deleted or replaced file is gone straight away; if your shared files matter, back them up another way. Cloudflare is an American company, and R2 can keep a bucket's data in the EU.

R2 charges per request, after a free monthly amount, and nothing for downloads. Prices are on [Cloudflare's pricing page](https://developers.cloudflare.com/r2/pricing/).

> **Note:** these steps follow Cloudflare's documentation as of November 2026. The two keys, the lock and each device's own access were tried on a real bucket in December 2026. Check that **Workspace settings** › **Storage** shows **Protected** at the end.

## Before you start

You need a Cloudflare account with R2 turned on, and two-factor login: **My Profile** › **Authentication**. The first time you use R2, Cloudflare asks you to add a payment method.

## The quick way

Shyspace can make the storage for you, with a code you create at Cloudflare.

1. In Shyspace, choose **Create or restore a workspace**, fill in both names, and choose **Set up Cloudflare for me**.
2. Choose **Open Cloudflare**. The page is already filled in. Choose **Review token**, then **Create token**, and copy the code.
3. Paste it in Shyspace, choose where to keep your data, and choose **Create workspace**.

Shyspace makes the bucket, both keys and the lock on messages, creates the workspace, and deletes the code.

> **Warning:** until it's deleted, anyone who has this code could take over your Cloudflare account, including any websites you have there. Don't send it to anyone. Shyspace never saves it, and first makes it stop working after an hour. If you create a code and don't use it, delete “shyspace setup” on [Cloudflare's API tokens page](https://dash.cloudflare.com/?to=/:account/api-tokens), because it won't expire by itself.

If a step fails, choose **Try again**, or **Cancel** to remove what was made so far. If you close Shyspace in the middle, a new bucket and up to two keys may be left in Cloudflare. The keys have the bucket's full name in theirs, such as `shyspace main (shyspace-1a2b3c4d5e6f7a8b)`. To remove them, delete the bucket's lock rule, then the bucket, then its keys. First check that none of your workspaces uses that bucket: **Workspace settings** › **Storage** shows its name.

If you'd rather not give Shyspace such a code, choose **Use my own S3 storage** and follow the steps below. It takes about 15 minutes: steps 1 and 2 before creating the workspace in step 3, and step 4 after.

## 1. Create the bucket

1. In the dashboard, open **R2 object storage**, then **Create bucket**.
2. Type a name for the bucket.
3. To keep the data in the EU, choose the **EU** jurisdiction. This can't be changed later.
4. Choose **Create bucket**. New buckets are private.

## 2. Make the two keys

Shyspace needs two keys for the bucket. The main key stays on your own devices, which use it to give each member's device its access. The members' key can only read, and everyone who joins gets it.

1. Open [Cloudflare's API tokens page](https://dash.cloudflare.com/?to=/:account/r2/api-tokens), or in **R2 object storage**, under **Account Details**, choose **Manage** next to **API Tokens**.
2. Choose **Create Account API token**.
3. For the main key, name it `shyspace main`, give it **Object Read & Write**, and choose **Apply to specific buckets only** with your bucket.
4. Choose **Create API Token**, then copy the **Access Key ID** and **Secret Access Key**. Cloudflare shows the secret only once.
5. Do the same again for the members' key: name it `shyspace members`, and give it **Object Read only**.

Cloudflare's list shows these names and not the keys, so they're how you tell the keys apart later.

## 3. Create the workspace

In Shyspace, create the workspace as in [Get started](../get-started.md#3-create-the-workspace), with:

- **Endpoint:** the address Cloudflare showed under your new keys, `https://<ACCOUNT_ID>.r2.cloudflarestorage.com`. For an EU bucket it's the one with `.eu` in it, `https://<ACCOUNT_ID>.eu.r2.cloudflarestorage.com`.
- **Bucket:** the bucket's name
- **Region:** `auto`, which Shyspace fills in
- **Main key:** the **Access Key ID** and **Secret Access Key** of the **Object Read & Write** token
- **Members' key:** those of the **Object Read only** token

**Test connection** tries both keys and tells you if they're the wrong way round or one can do too much.

## 4. Lock the messages

1. In Shyspace, open **Workspace settings** › **Storage** and expand **How to protect your bucket**. It names the workspace's folder: a long ID followed by `/`.
2. At Cloudflare, open the bucket's **Settings** › **Bucket lock rules** › **Add rule**.
3. Name the rule, set the prefix to the folder followed by `ops/`, for example `3f9c2a…/ops/`, and keep objects indefinitely.
4. Choose **Save changes**.

Lock only `ops/`. Don't lock `mls/`: Shyspace repairs it by overwriting. And never lock the whole bucket: Shyspace deletes and replaces some of its own files, such as invites and deleted files.

To delete the workspace's data one day, remove this rule first.

## 5. Check it

In Shyspace, choose **Check again** in **Workspace settings** › **Storage**. It should show **Protected**.

## Keep access going

Your app renews everyone's access while it's open, and each renewal lasts seven days. If none of your devices opens Shyspace for a week, the others can still talk to whoever is online, but what they write waits on their device until one of yours is back.

## If your workspace has one shared key

Workspaces made before Shyspace had separate keys share one key that everyone can write with. In **Workspace settings** › **Storage**, choose **Set up** under **Give each device its own access**. Make the two keys as in step 2, paste them, and choose **Check keys and start**. Save the new recovery kit the app shows.

Each device gets its own access the next time its app is open and up to date, and the list shows who has moved. If someone never comes back, choose **Finish without them…**: they can still read everything, but until their app is open and up to date, what they write only reaches people who are online at the same time. Once everyone has moved, the app asks you to delete the old key.

If you change your mind before that, choose **Go back to one key…**. Everyone goes on with the shared key, and the app shows a recovery kit that matches it.

## Change a key later

Removing a member doesn't call for a new key. You need a new main key when one of your own devices is lost or removed, since it had the main key; the app asks you then. Create a new API token as in step 2, under another name such as `shyspace main 2`, rather than rolling the old one's secret, because Shyspace refuses a key a removed device had. [Change the storage key](change-the-key.md) has the steps.
