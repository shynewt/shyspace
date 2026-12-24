---
title: Troubleshooting
summary: The usual problems when setting up and running a workspace, and how to fix them.
---

## Test connection fails

The message under **Test connection** says which step failed, followed by your storage provider's own message. The usual causes:

- The endpoint is wrong. It's the provider's address without the bucket name, such as `https://s3.fr-par.scw.cloud`; each provider's page gives the exact form.
- The region doesn't match the bucket. On Cloudflare R2 it's always `auto`.
- The bucket name has a typo, or the bucket is in a different project or account from the key.
- The key isn't allowed to use this bucket. At the provider, check that it can read, write, list and delete objects in it. On Cloudflare R2, check that the main key has **Object Read & Write** and the members' key **Object Read only**, and that they aren't swapped.
- Part of the secret key is missing. Most providers show it only once, so if in doubt, make a new key.

## Storage says "Partly protected"

A correct setup at Scaleway, Backblaze, AWS or MinIO should show this. The bucket keeps old versions, but the app can't see whether the members' key may delete them, so do the [protection check](storage/choose-a-provider.md#check-the-protection) once.

## Storage says "Your storage can lose data"

The bucket doesn't keep deleted or overwritten data, so anyone with its keys could destroy your history. Follow your [provider's page](storage/choose-a-provider.md) to turn on versioning or a lock, then choose **Check again**.

## Storage says "Couldn't check old versions"

The bucket keeps versions, but the members' key isn't allowed to read old ones, so the app can't check that they hold your data. Add `s3:GetObjectVersion` to the key's permissions (your [provider's page](storage/choose-a-provider.md) has the full list), then choose **Check again**.

## Storage says "Couldn't check yet"

No check has finished yet, or the last one failed. The app tries again every hour; choose **Check again** to see the error now.

## Someone is stuck on "Waiting for the admin…"

The admin lets people in from their own app, so it has to be open. Ask the admin to open the menu under the workspace's name and choose **Join requests**. If the invite is older than 7 days or was already used, make a new one.

## "This workspace is already on this device" when joining again

You were removed from the workspace, and this computer still has its history: either it hasn't been online since, or you were removed while it ran Shyspace 0.1.8 or earlier. Open Shyspace while online first; it then deletes that copy itself. If the workspace stays, choose **Leave workspace** in the menu under its name, then join with the new invite.

## "This workspace was made by a different version of shyspace"

The workspace on this device was saved in a format this version of Shyspace can't read. Shyspace doesn't carry workspaces over a change of format yet.

1. Make sure Shyspace is up to date, then choose **Try again**.
2. If it still won't open, choose **Remove from this device**. This deletes the workspace from this device only.
3. A change of format reaches every device at once, and the recovery kit can't restore the old workspace either. The admin creates a new workspace and invites everyone again. The old history doesn't come along.

## It says "Waiting for the admin's app"

On Cloudflare R2, each device's access lasts seven days and is renewed by the admin's app. If the admin hasn't opened Shyspace for a week, what you write waits on your device and still reaches whoever is online. It all goes up once one of the admin's devices is back.

## Someone can't sync after a key change

If the old key was deleted before their app moved to the new one, their app can't reach the bucket. It gets the new key from another member as soon as one is online, without anyone doing anything; until then their app says the storage key on this device no longer works. If their app says it has been away too long to get the new key, they choose **Leave workspace…** on their computer, then join again with a new invite. If it says **This device may have been removed**, your app turned it away as no longer a member: most likely it was removed while away. It then hides the workspace, but keeps it. If that was a mistake, **Check again** brings the workspace back once the device can reach it. If they were removed, they choose **Delete from this device…** and join again with a new invite. Their old membership stays listed until you remove it, and removing it starts another key change. Next time, wait until everyone shows **Moved** before you delete the old key.

## "The old key still works"

The old key is still active at the provider, perhaps because a different key was deleted. Delete the old one at the provider, then choose **Check again**.

## Windows says it protected your PC

The Windows installer isn't signed yet. Choose **More info**, then **Run anyway**.

## The app doesn't start on Linux

It needs a recent system: Ubuntu 24.04, Debian 13, Fedora 40 or newer.

## Still stuck?

Search the [open issues](https://github.com/shynewt/shyspace/issues), or open a new one. Never paste invite codes, recovery kits or bucket keys into an issue.
