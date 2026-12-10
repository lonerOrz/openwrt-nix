{
  formats,
  lib,
  writeShellScript,
  pkgs,
  sops,
  openwrt-imagebuilder ? null,
}:
let
  nuci = pkgs.callPackage ./nuci.nix { };
  firmware =
    if openwrt-imagebuilder != null then
      pkgs.callPackage ./firmware.nix {
        inherit openwrt-imagebuilder nuci;
      }
    else
      null;
in
{
  writeUci =
    configuration:
    let
      res = lib.evalModules {
        modules = [
          {
            _module.args = {
              inherit pkgs;
            };
          }
          ./module-options.nix
          configuration
        ];
      };
      filesJson = map (
        f:
        {
          path = f.path;
          executable = f.executable;
        }
        // (lib.optionalAttrs (f.base64 != null) {
          content = {
            base64 = f.base64;
          };
        })
        // (lib.optionalAttrs (f.content != null) {
          content = f.content;
        })
        // (lib.optionalAttrs (f.source != null) {
          source = toString f.source;
        })
        // (lib.optionalAttrs (f.checksum != null) {
          inherit (f) checksum;
        })
        // (lib.optionalAttrs (f.mode != null) {
          inherit (f) mode;
        })
      ) res.config.uci.files;
      json = (formats.json { }).generate "uci.json" {
        inherit (res.config.uci)
          packageManager
          settings
          secrets
          packages
          packageSources
          sshKeys
          rawUci
          remove
          restartServices
          rootPasswordSecret
          ;
        files = filesJson;
      };
      verboseFlag = lib.optionalString res.config.uci.verbose "--verbose ";
      portFlag = lib.optionalString (
        res.config.uci.port != null
      ) "--port ${toString res.config.uci.port} ";
      identityFlag = lib.optionalString (
        res.config.uci.identity != null
      ) "--identity ${lib.escapeShellArg res.config.uci.identity} ";
    in
    {
      inherit json;
      command = writeShellScript "uci-commands" ''
        set -euo pipefail
        export PATH="${
          lib.makeBinPath [
            pkgs.openssh
            sops
          ]
        }:$PATH"
        if [ "$#" -lt 1 ]; then
          ${nuci}/bin/nuci compile "${json}" "$@"
        else
          TARGET="$1"
          shift
          ${nuci}/bin/nuci deploy "${json}" \
            --target "$TARGET" \
            ${verboseFlag}\
            ${portFlag}\
            ${identityFlag}\
            --watchdog-timeout "${toString res.config.uci.watchdogTimeout}" \
            "$@"
        fi
      '';
    };
  inherit nuci;
  buildFirmware =
    if firmware != null then
      firmware.buildFirmware
    else
      throw "buildFirmware requires 'openwrt-imagebuilder' to be passed to nix/default.nix";
}
