{
  lib,
  stdenv,
  craneLib,
  advisoryDb ? null,
}:

let
  buildRustApp =
    {
      srcDir ? null,
      src ? null,
      nativeBuildInputs ? [ ],
      buildInputs ? [ ],
      meta ? { },
    }:
    assert lib.assertMsg (
      (srcDir == null) != (src == null)
    ) "buildRustApp requires exactly one of srcDir or src";
    let
      appSrc =
        if srcDir != null then
          lib.sources.sourceByRegex srcDir [
            "Cargo.lock"
            "Cargo.toml"
            "build[.]rs"
            "[.]cargo(/config([.]toml)?)?"
            "(src|tests|examples|benches)(/.*)?"
          ]
        else
          src;
      # Read Cargo metadata without materializing the filtered source.
      sourceRoot = if appSrc._isLibCleanSourceWith or false then appSrc.origSrc else appSrc;
      cargoToml = sourceRoot + "/Cargo.toml";
      cargoLock = sourceRoot + "/Cargo.lock";
      manifest = builtins.fromTOML (builtins.readFile cargoToml);
      inherit (manifest.package) name version;
      common = {
        pname = name;
        src = appSrc;
        inherit
          version
          cargoToml
          nativeBuildInputs
          buildInputs
          ;
        cargoVendorDir = craneLib.vendorCargoDeps { inherit cargoLock; };
        strictDeps = true;
        doCheck = stdenv.buildPlatform.canExecute stdenv.hostPlatform;
        # Cargo caps dependency lints, leaving warnings fatal for our local crates.
        RUSTFLAGS = "-Dwarnings";
      };
      cargoArtifacts = craneLib.buildDepsOnly common;
      tests = {
        clippy = craneLib.cargoClippy (
          common
          // {
            inherit cargoArtifacts;
            cargoClippyExtraArgs = "--all-targets -- -D warnings";
          }
        );
        fmt = craneLib.cargoFmt common;
      }
      // lib.optionalAttrs (advisoryDb != null) {
        audit = craneLib.cargoAudit {
          src = appSrc;
          advisory-db = advisoryDb;
          inherit (common) pname version;
        };
      };
    in
    craneLib.buildPackage (
      common
      // {
        inherit cargoArtifacts;
        passthru = { inherit tests; };
        meta = {
          mainProgram = manifest.package.default-run or name;
        }
        // meta;
      }
    );
in
buildRustApp
