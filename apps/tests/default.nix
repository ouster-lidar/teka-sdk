{ sdk }:

let
  inherit (sdk.inputs.nixpkgs) lib;
in
lib.genAttrs (lib.attrNames sdk.packages) (
  system:
  let
    pkgs = sdk.inputs.nixpkgs.legacyPackages.${system};
  in
  lib.optionalAttrs (lib.hasSuffix "-linux" system) (
    {
      sdk-api = import ./sdk-api.nix { inherit sdk system; };
      flake-output-overlays = pkgs.callPackage ./flake-output-overlays.nix {
        mkAppOutputs = sdk.lib.mkAppOutputs;
        nixpkgs = sdk.inputs.nixpkgs;
      };
      signed-images = pkgs.callPackage ./signed-images.nix { inherit sdk; };
      example-templates = import ./templates.nix { inherit sdk system; };
    }
    // import ./app-packaging.nix { inherit sdk system; }
    // import ./rust-source.nix { inherit sdk system; }
    // import ./hello-world.nix {
      inherit sdk system;
      example = import ./example.nix {
        inherit sdk;
        name = "hello-world";
      };
    }
  )
)
