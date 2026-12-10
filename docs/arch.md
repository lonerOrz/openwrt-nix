# Architecture

nuci compiles a Nix description of an OpenWrt router into UCI commands and pushes them over SSH.

```text
Nix config ──► uci.json ──► nuci CLI ──► SSH ──► OpenWrt target
```

- **Nix**: `writeUci` evaluates the configuration and writes `uci.json`. `buildFirmware` bakes the same output into an image.
- **CLI**: `compile` prints the UCI plan, `diff` compares it with the target, `deploy` applies it.
- **Target**: runs the generated shell script under `set -e`, with a backup and a rollback watchdog.

## Deploy sequence

1. Write `authorized_keys` and the root password, so a later auth change cannot lock you out.
2. Install packages, then write files. Both run before UCI, so a package's default config cannot overwrite yours.
3. Back up `/etc/config` to `/etc/.uci-rollback-backup` and arm the rollback watchdog.
4. Apply the UCI commands, committing after each config.
5. Touch `/tmp/.nuci-deploy-ok`. From here the watchdog will not roll back.
6. Reload services in the background, then restart the ones listed in `restartServices`.
7. Reconnect over SSH and kill the watchdog.

The sentinel and the reconnect kill cover different failures. The sentinel stops a rollback after a completed apply. The kill stops one after a successful reconnect. If the session dies before either, the watchdog restores the backup when it times out.

A third guard catches a reboot mid-deploy: if the device comes back before the deploy finishes, `/etc/init.d/nuci_rollback` restores the backup on boot and removes itself.

## Properties

- Repeated deploys leave no duplicate or stale declared configuration.
- `nuci diff` shows what would change without touching the target.
- Secrets stay out of the Nix store. SOPS decrypts them at compile time and they print as `<secret:name>`.
- opkg and apk, including local package files.
- `buildFirmware` produces an image with the configuration already applied.
