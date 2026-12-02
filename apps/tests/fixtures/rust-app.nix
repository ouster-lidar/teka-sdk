{ lib, teka }:
let
  # The detached source has no parent SDK checkout or Cargo configuration.
  src = lib.cleanSourceWith {
    src = ../../examples/hello-pub;
    name = "detached-rust-app";
    filter =
      path: type:
      type == "directory"
      || lib.hasSuffix ".rs" path
      || lib.hasSuffix ".toml" path
      || lib.hasSuffix ".lock" path;
  };
  app = teka.lib.buildRustApp {
    inherit src;
    meta.mainProgram = "hello-pub";
  };
in
(teka.lib.mkAppImage {
  services.main.program = app;
}).overrideAttrs
  (_: {
    passthru = {
      inherit app;
      registryApp = teka.lib.buildRustApp { srcDir = ./registry-consumer; };
    };
  })
