---
title: Known limits
summary: What Shyspace can't do yet, so you know before your team relies on it.
---

## Devices

- Phone apps are planned ([#19](https://github.com/shynewt/shyspace/issues/19)).
- A member who loses their only device has to join again as a new member, because only the admin has a [recovery kit](recovery-kit.md) ([#54](https://github.com/shynewt/shyspace/issues/54)).

## The admin

- A workspace has one admin, and only the admin can invite, let in and remove people, or change the storage settings ([#5](https://github.com/shynewt/shyspace/issues/5)).
- The admin role lives on the admin's computer. If that computer is lost, the [recovery kit](recovery-kit.md) brings the role back; without the kit, nobody can add or remove members any more.

## Storage

- Only on [Cloudflare R2](storage/cloudflare-r2.md) does each device get its own access. Anywhere else, every member's app holds one shared key, so a member could delete data the bucket doesn't keep, and a removed member keeps the key until you [change it](storage/change-the-key.md). Set the bucket up as your [provider's page](storage/choose-a-provider.md) shows.
- With its own access for each device, a removed person's app could still change the files that person uploaded, for up to seven days. It can still download the encrypted data, though not read anything new.
- That access is renewed by the admin's app. If the admin's devices are all off for a week, what others write reaches only people who are online, until one is back.
- A workspace can't move to another bucket or provider.
- The storage provider sees who writes, how much and when, and the name someone types when asking to join ([#276](https://github.com/shynewt/shyspace/issues/276)). It can't see what anyone writes.

## Features

- Huddles are voice only, with up to 8 people: no video or screen sharing. Voice is encrypted between devices but not yet with the channel's own key ([#275](https://github.com/shynewt/shyspace/issues/275)).
- A deleted message stays in the copies of people who had already synced it, so deleting can't take back a secret.
- There is no single sign-on, no compliance export and no admin access to private channels, which larger companies often require.
