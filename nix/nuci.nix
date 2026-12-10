{
  rustPlatform,
  lib,
}:
let
  cargoToml = builtins.fromTOML (builtins.readFile ../Cargo.toml);
  src = builtins.path {
    path = ../.;
    name = "nuci-src";
    filter =
      name: type:
      let
        base = baseNameOf name;
        isInsideSrc = lib.hasPrefix (toString ../. + "/src") name;
        # Lib-test fixtures live in src/compile/testdata and are covered by
        # isInsideSrc; tests/** is kept for the integration suite.
        isInsideTests = lib.hasPrefix (toString ../. + "/tests") name;
      in
      base == "Cargo.toml"
      || base == "Cargo.lock"
      || (type == "directory" && base == "src")
      || (type == "directory" && base == "tests")
      || isInsideSrc
      || isInsideTests;
  };
in
rustPlatform.buildRustPackage {
  pname = cargoToml.package.name;
  version = cargoToml.package.version;
  inherit src;
  cargoTestFlags = [ "--lib" ];
  cargoLock = {
    lockFile = ./../Cargo.lock;
  };

  meta = {
    description = "Declarative OpenWrt UCI configuration compiler and deployer";
    homepage = "https://github.com/lonerOrz/openwrt-nix";
    license = lib.licenses.mit;
    maintainers = with lib.maintainers; [ lonerOrz ];
    platforms = lib.platforms.unix;
  };
}
