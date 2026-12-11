{
  description = "Teka SDK and CLI";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

    crane.url = "github:ipetkov/crane/master";

    rustsecAdvisoryDb = {
      url = "github:RustSec/advisory-db";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      crane,
      rustsecAdvisoryDb,
      ...
    }:
    let
      inherit (nixpkgs) lib;
      nixpkgsRev = nixpkgs.rev;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      mkTeka =
        pkgs:
        pkgs.callPackage ./nix/packages/teka-cli.nix {
          inherit nixpkgsRev;
          gitRev = self.shortRev or self.dirtyShortRev or null;
          craneLib = crane.mkLib pkgs;
          advisoryDb = rustsecAdvisoryDb;
        };
      perSystem = lib.genAttrs systems (
        system:
        import ./nix {
          sdk = self;
          inherit crane mkTeka nixpkgsRev;
          pkgs = import nixpkgs {
            inherit system;
            config.allowUnfreePredicate = pkg: lib.getName pkg == "tart";
          };
        }
      );
      outputFor = name: lib.mapAttrs (_: outputs: outputs.${name}) perSystem;
      examples = import ./apps { sdk = self; };
    in
    {
      lib = {
        certs.app.dev = builtins.readFile ./nix/apps/dev-keys/apps.pem;
        inherit (import ./nix/apps/erofs-mkfs.nix { inherit lib; }) mkErofsImageScript;
        mkAppOutputs = import ./nix/apps {
          inherit nixpkgs crane rustsecAdvisoryDb;
          tekaFor = system: self.packages.${system}.teka;
        };
      };

      inherit (examples) teka;

      templates = examples.templates // {
        default = examples.templates.hello-world;
      };

      packages = lib.mapAttrs (
        system: outputs: (examples.packages.${system} or { }) // outputs.packages
      ) perSystem;
      apps = outputFor "apps";
      devShells = outputFor "devShells";
      checks = lib.recursiveUpdate (outputFor "checks") examples.checks;

      overlays.default =
        final: _:
        let
          inherit (final.stdenv) buildPlatform hostPlatform;
        in
        {
          teka =
            if buildPlatform == hostPlatform then self.packages.${hostPlatform.system}.teka else mkTeka final;
        };
    };
}
