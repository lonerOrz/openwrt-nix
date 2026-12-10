# nuci

nuci turns a Nix description of an OpenWrt router into UCI commands and deploys them over SSH.

```text
Nix config ──► uci.json ──► nuci CLI ──► SSH ──► OpenWrt target
```

## CLI quick reference

```bash
nuci compile ./uci.json                              # Compile; secrets print as <secret:name>
nuci compile ./uci.json --show-secrets               # Print the plan with plaintext secrets
nuci compile ./uci.json --no-sops                    # Skip decryption; @name@ stays verbatim
nuci compile ./uci.json --no-sops --require-resolved # Fail on any unresolved placeholder
nuci diff    ./uci.json --target root@192.168.1.1    # Read-only diff
nuci deploy  ./uci.json --target root@192.168.1.1    # Deploy with 60s watchdog
nix run .#example -- "root@192.168.1.1" --force      # Flake one-shot deploy
```

`compile` and `diff` print `<secret:name>` wherever a secret resolved; `--show-secrets` prints the plaintext instead. `--no-sops` skips decryption, so `@name@` stays in the plan and you can read it without the SOPS key. `--require-resolved` makes a leftover placeholder an error. It only matters together with `--no-sops`, and firmware builds use it so an image never ships a placeholder.

## Docs

- [Architecture](arch.md): components, deploy sequence, rollback.
- [Nix module options](nix-options.md): every option.
- [Examples](example.md): copy-paste snippets.
