---
title: Connect to Immich
description: Make an API key and connect Picha to your server.
---

## 1. Make an API key

In Immich, open **Account Settings**, then **API Keys**, and make a key with only these permissions:

| Permission | Used for |
|---|---|
| `user.read` | Checking the key, and showing whose it is |
| `asset.upload` | Asking which files Immich has, and uploading |
| `asset.read` | Finding photos that were uploaded before you used Picha |

## 2. Enter it in Picha

Open Picha, and enter the address of your server and the key. Picha checks both with your server, and
says which permissions are missing. The key is kept in
your desktop's keyring, not in a file.

:::caution
With an address that starts with `http://`, others on the same network could read your key. Picha warns you about it.
Use `https://` if your server has it.
:::

## 3. Choose the first source

A source is a camera card, or any other folder with photos and videos. Choose one, and Picha shows what is on it.
Nothing is copied until you [import](/guides/import/).

## More than one server

**Preferences** → **Servers** lists them, and one is the default. Each has its own key, which is never sent to another
server.

The pencil beside a server changes its name, address or key. Only do that for the same Immich, such as when it moves to
another address. Add another Immich as a new server, as Picha remembers what it has uploaded to each.
