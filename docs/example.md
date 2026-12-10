# Configuration examples

## Network and firewall

```nix
{
  uci.settings = {
    system.system = [ { _type = "system"; hostname = "rauter"; } ];
    network = {
      lan = { _type = "interface"; device = "br-lan"; proto = "dhcp"; };
      wan = { _type = "interface"; proto = "pppoe"; username = "@wan_user@"; password = "@wan_pass@"; };
    };
    firewall.guest = { _type = "zone"; name = "guest"; network = [ "guest" ]; input = "REJECT"; output = "ACCEPT"; };
  };
  uci.watchdogTimeout = 120;
}
```

## Wireless

Secrets use `@name@` placeholders, not sops-nix's `{{name}}`. They are resolved from decrypted SOPS values in memory at compile time.

```nix
{
  uci.settings.wireless = {
    radio0 = { _type = "wifi-device"; type = "mac80211"; channel = "auto"; band = "2g"; };
    default_radio0 = {
      _type = "wifi-iface"; device = "radio0"; network = "lan";
      mode = "ap"; ssid = "home-2.4"; encryption = "sae-mixed"; key = "@wifi_password@";
    };
  };
  uci.secrets.sops.files = [ ./secrets.yml ];
}
```

## Packages

`opkgFeeds` and `apkRepositories` are mutually exclusive and must match `packageManager`.

```nix
{
  uci.packageManager = "opkg"; # or "apk"
  uci.packages = [ "-tcpdump" "htop" ];
  uci.packageSources = {
    opkgFeeds = [ "src/gz custom https://dl.openwrt.org/packages" ];
    # apkRepositories = [ "https://dl.openwrt.org/packages" ];
    localPackages = [ "./packages/luci-app-custom_1.0_all.ipk" ];
  };
}
```

## Custom files

```nix
{
  uci.files = [
    { path = "/etc/config.txt"; content = "key=value\n"; }
    {
      path = "/usr/bin/blob";
      base64 = "aGVsbG8=";
      executable = true;
      checksum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    }
    # read the body from a file; binary content is base64-encoded for you
    { path = "/usr/share/app/logo.png"; source = ./logo.png; }
    # a body filled by @tinc_key@ defaults to mode 0600
    { path = "/etc/tinc/rsa_key.priv"; content = "@tinc_key@"; }
  ];
}
```

## Removing sections

A section left out of `settings` stays on the target. To delete one, name it in `uci.remove`. The delete is guarded, so a second deploy does nothing.

```nix
{
  uci.remove = [ "network.old" "dhcp.odhcpd" ];
}
```

## Restarting services

`reload_config` covers most changes. List a service here when it needs a full restart.

```nix
{
  uci.restartServices = [ "tinc" ];
}
```

## Raw UCI commands

```nix
{
  uci.rawUci = [
    "uci rename network.lan=lan0"
    "uci reorder wireless.@wifi-iface[0]=1"
  ];
}
```

## Firmware build

```nix
exampleFirmware = uci.buildFirmware {
  configuration = ./example.nix;
  profile = "linksys_e8450-ubi";
};
```
