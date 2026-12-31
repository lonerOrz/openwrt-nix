# Nix module options

## Contents

1. [Core](#core)
2. [UCI configuration](#uci-configuration)
3. [Packages](#packages)
4. [Files and keys](#files-and-keys)
5. [Secrets and raw commands](#secrets-and-raw-commands)
6. [Library functions](#library-functions)

## Core

| Option                   | Type                    | Default  | Description                                                                                                                                                |
| ------------------------ | ----------------------- | -------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `uci.packageManager`     | `enum [ "opkg" "apk" ]` | `"opkg"` | Package manager backend. Use apk on OpenWrt 25.12+, opkg on older releases.                                                                                |
| `uci.watchdogTimeout`    | `int`                   | `60`     | Rollback watchdog timeout in seconds.                                                                                                                      |
| `uci.verbose`            | `bool`                  | `false`  | Pass `--verbose` to `deploy` (stage banners and remote `set -x`). A CLI `-v` takes precedence.                                                             |
| `uci.port`               | `nullOr int`            | `null`   | SSH port injected into `deploy`. Transport only; `compile` and `diff` ignore it. A CLI `--port` takes precedence.                                          |
| `uci.restartServices`    | `listOf str`            | `[]`     | Init scripts to restart after the config is applied, e.g. `[ "network" ]`.                                                                                 |
| `uci.rootPasswordSecret` | `nullOr str`            | `null`   | Secret key holding the root password. Defaults to `root_password`.                                                                                         |
| `uci.identity`           | `nullOr str`            | `null`   | SSH identity path injected as `--identity`, shell-quoted. A string rather than a path, so the key stays out of the Nix store. A CLI `-i` takes precedence. |

## UCI configuration

| Option         | Type                          | Default | Description                                                                                                                         |
| -------------- | ----------------------------- | ------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `uci.settings` | `(pkgs.formats.json {}).type` | `{}`    | UCI configuration, as config → section → option.                                                                                    |
| `uci.remove`   | `listOf str`                  | `[]`    | Named sections to delete, as `"config.section"`. The delete is guarded, so a second deploy is a no-op. Only named sections qualify. |

`deploy` touches only what `settings` declares and `remove` names. Every other section in the config file is left alone. Declaring a list replaces all anonymous sections of that type and keeps named sections of the same type. Each new anonymous section gets its options through the ID `uci add` returns, so a kept named section is never written to. To delete a named section, list it in `remove`.

## Packages

| Option                               | Type                       | Default | Description                                                                  |
| ------------------------------------ | -------------------------- | ------- | ---------------------------------------------------------------------------- |
| `uci.packages`                       | `listOf str`               | `[]`    | Packages to install; prefix `-` to remove, e.g. `-tcpdump`.                  |
| `uci.packageSources.opkgFeeds`       | `listOf str`               | `[]`    | opkg feeds (`src/gz <name> <url>`), written to `/etc/opkg/customfeeds.conf`. |
| `uci.packageSources.apkRepositories` | `listOf str`               | `[]`    | apk repository URLs, written to `/etc/apk/repositories.d/customfeeds.list`.  |
| `uci.packageSources.localPackages`   | `listOf (either str path)` | `[]`    | Local `.ipk` / `.apk` files, streamed to the target `/tmp/`.                 |

`opkgFeeds` and `apkRepositories` are mutually exclusive and must match `packageManager`.

## Files and keys

| Option        | Type                 | Default | Description                                                  |
| ------------- | -------------------- | ------- | ------------------------------------------------------------ |
| `uci.files`   | `listOf (submodule)` | `[]`    | Custom files; see below.                                     |
| `uci.sshKeys` | `listOf str`         | `[]`    | Written to `/etc/dropbear/authorized_keys` with mode `0600`. |

An `sshKeys` entry may carry an OpenSSH `command="..."` restriction, but the value must not contain shell metacharacters: `;`, `&`, `|`, backtick, `$`, `(`, `)`, `<`, `>`. `is_valid_authorized_key` rejects them, treating a `command=` that embeds shell syntax as an injection vector rather than a literal. For restricted keys, keep the command to a quoted program path plus arguments, with no shell operators.

### `uci.files.*`

| Option       | Type          | Default  | Description                                                                                                                |
| ------------ | ------------- | -------- | -------------------------------------------------------------------------------------------------------------------------- |
| `path`       | `str`         | required | Absolute destination path on the target.                                                                                   |
| `content`    | `nullOr str`  | `null`   | Text content; an empty string creates a zero-byte file. One of `content`, `base64`, `source`.                              |
| `base64`     | `nullOr str`  | `null`   | Base64 binary content. One of `content`, `base64`, `source`.                                                               |
| `source`     | `nullOr path` | `null`   | Local file to read the body from; binary content is base64-encoded. One of `content`, `base64`, `source`.                  |
| `checksum`   | `nullOr str`  | `null`   | Expected SHA256; skips the write if the target hash matches.                                                               |
| `executable` | `bool`        | `false`  | Sets `0755` when `mode` is unset; ignored otherwise.                                                                       |
| `mode`       | `nullOr str`  | `null`   | Octal permissions, e.g. `"0600"`. Defaults to `0600` for a body filled by `@name@`, `0755` when `executable`, else `0644`. |

Each file is written to `<path>.tmp`, created `0600` and widened to the target mode afterwards, so a secret body is never briefly world-readable. `base64` payloads are checked before connecting, so an undecodable body cannot fail on the target.

A directory `source` replaces `path` wholesale: the target is removed with `rm -rf` and every file under `source` is written back. Because that deletes, `path` must be an absolute path below a top-level directory, and `/`, `/etc`, `/etc/config`, `/usr`, `/var` and the other system roots are rejected.

## Secrets and raw commands

| Option                   | Type          | Default | Description                                                                              |
| ------------------------ | ------------- | ------- | ---------------------------------------------------------------------------------------- |
| `uci.secrets.sops.files` | `listOf path` | `[]`    | SOPS-encrypted files, decrypted in memory at compile time to fill `@name@` placeholders. |
| `uci.rawUci`             | `listOf str`  | `[]`    | Raw UCI command lines; each must start with `"uci "`.                                    |

`@name@` placeholders work in `settings` option values, `opkgFeeds`, `apkRepositories`, `rawUci`, text `files.content` (including a text `files.source`), and `sshKeys`. They are not substituted in `packages`, `localPackages`, or `files.base64`.

## Library functions

The functions live in `nix/default.nix`.

### `writeUci configuration`

Returns `json`, a derivation producing `uci.json`, and `command`, a wrapper script running `nuci compile` or `nuci deploy`.

### `buildFirmware { configuration, profile, release ? null }`

Bakes the compiled UCI directives into `/etc/uci-defaults/99-nuci-bootstrap`. It inherits `settings`, `remove`, `packages`, `packageSources`, `sshKeys`, `files`, and `rawUci`.
