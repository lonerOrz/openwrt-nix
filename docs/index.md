# nuci

nuci is a declarative OpenWrt UCI configuration compiler and SSH deployer that describes configuration in Nix and safely pushes it to the target device.

```text
Nix config ──► uci.json ──► nuci CLI ──► SSH ──► OpenWrt target
```

## CLI Quick Reference

```bash
nuci compile ./uci.json                              # Compile; secrets print as <secret:name>
nuci compile ./uci.json --show-secrets               # Print the plan with plaintext secrets
nuci compile ./uci.json --no-sops                    # Skip decryption; @name@ stays verbatim
nuci compile ./uci.json --no-sops --require-resolved # Fail on any unresolved placeholder
nuci diff    ./uci.json --target root@192.168.1.1    # Read-only diff
nuci deploy  ./uci.json --target root@192.168.1.1    # Deploy with 60s watchdog
nix run .#example -- "root@192.168.1.1" --force      # Flake one-shot deploy
```

`compile` and `diff` mask every resolved secret as `<secret:name>`; `--show-secrets` prints plaintext instead. `--no-sops` skips decryption, so `@name@` placeholders pass through verbatim and a plan can be inspected without the SOPS key. `--require-resolved` turns a leftover placeholder into an error; it only has an effect together with `--no-sops`, and image builds use it so a firmware never bakes a placeholder onto the device.

## Documentation

- [Architecture](arch.md) — components, deployment lifecycle, idempotency, rollback.
- [Nix Module Options](nix-options.md) — full option specification.
- [Examples](example.md) — copy-paste Nix snippets.
