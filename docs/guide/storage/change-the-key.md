---
title: Change the storage key
summary: When a bucket key has to be replaced, and how to do it without cutting anyone off.
---

When a key needs replacing, Shyspace asks the admin for a new one and shows the steps in **Workspace settings › Storage**. When that happens depends on your workspace.

If each device has its own access (Cloudflare R2), removing a member needs no new key. Only the main key matters, and only your own devices have it. The app asks for a new one after you remove a device of yours, such as a lost laptop.

If everyone shares one key, a removed member keeps it until you replace it. They can't read anything new, but they could delete data, or see how much and when people write. So the app asks for a new key after each removal.

If you share one key on Cloudflare R2, choose **Set up** when the app asks, instead of making another shared key. It gives each device its own access, so you won't have to change the key again after a removal. [Cloudflare R2](cloudflare-r2.md#if-your-workspace-has-one-shared-key) has the steps.

## Before you start

You need to be the admin and able to sign in at your storage provider. The steps take a few minutes. With a shared key, step 3 also waits until every member has opened the app, which can take longer. A new main key doesn't: the others never had the old one, so you can go straight from step 2 to step 4.

## 1. Make a new key at your provider

Give it the same rights as the old one, limited to this bucket. It has to be a brand-new key with its own access key: Shyspace refuses any access key a removed member had, so giving the old key a new secret won't do.

- On Cloudflare R2, create a new API token as in [Cloudflare R2](cloudflare-r2.md#2-make-the-two-keys). A main key needs **Object Read & Write**; a members' key **Object Read only**.
- On Scaleway, generate a new API key for the `shyspace-members` application, as in [Scaleway](scaleway.md#2-make-the-members-key).
- On Backblaze B2, make a new key with `b2 key create`, as in [Backblaze B2](backblaze-b2.md#2-make-the-members-key).
- On AWS, in **IAM** › **Users**, open `shyspace-members`, then **Security credentials** › **Create access key**, as in [AWS S3](aws-s3.md#2-make-the-members-key).
- On MinIO, add a new user with the same policy, as in [MinIO](minio.md#2-make-the-members-key).

## 2. Save it in Shyspace

1. In **Workspace settings › Storage**, paste the new **Access key ID** and **Secret access key**, then choose **Save storage settings**. If each device has its own access, choose **Replace…** next to the main key or the members' key instead, paste it, and choose **Check key and save**. The app tests the key against the bucket first. A shared or members' key then goes, encrypted, to the current members only; a main key stays on your own devices.
2. If the app shows a new recovery kit, save it in place of the old one, which holds the old key and stops working in step 4. A new main key doesn't change the kit. If you closed the new kit before saving it, choose **Show the new kit** in the same place.

## 3. Wait until everyone has moved

The steps list each member as **Moved** or **Not yet**, or as **1 of 2 devices** if they use more than one, and a device moves the next time it syncs. Wait until everyone shows **Moved**. Anyone who hasn't moved when you delete the old key is cut off until they and another member are online at the same time: the other member's app then hands them the new key on its own. If their app says it has been away too long to get the new key, they choose **Leave workspace…** and join again with a new invite, and removing their old membership starts another key change.

## 4. Delete the old key

Delete it at your provider. The app shows the access key ID of each key to delete. On AWS, deactivate it first, then delete it. Cloudflare lists keys by the name you gave them, so make sure you don't delete one you just made. Then choose **I deleted the old key**, and the app checks that the old key is refused.

Invites made before the change stop working once the old key is deleted, since their links are signed with it; make new ones. The steps remind you while any invite is open or waiting for your answer, and someone trying an old invite is told to ask you for a new one.

If you decide not to change the key, choose **Don't change the key**, or **Don't delete it** once the new one is in place. The old key may then keep working for anyone who has it.
