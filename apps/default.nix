{ sdk }:

let
  inherit (sdk.inputs.nixpkgs) lib;
  catalog = import ./examples;
  builds = sdk.lib.mkAppOutputs {
    self = sdk;
    apps = catalog.apps;
  };
in
{
  inherit (builds) packages teka;
  inherit (catalog) templates;
  checks = lib.recursiveUpdate builds.checks (import ./tests { inherit sdk; });
}
