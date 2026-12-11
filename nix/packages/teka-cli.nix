{
  lib,
  stdenv,
  craneLib,
  advisoryDb ? null,
  buildPackages,
  installShellFiles,
  bashInteractive,
  fish,
  zsh,
  openssl,
  pkg-config,
  portable ? false,
  gitRev ? null,
  nixpkgsRev ? (builtins.fromJSON (builtins.readFile ../../flake.lock)).nodes.nixpkgs.locked.rev,
}:
let
  common = {
    pname = "teka-cli";
    version = (builtins.fromTOML (builtins.readFile ../../Cargo.toml)).workspace.package.version;
    src = import ./source.nix {
      inherit lib craneLib;
      cli = true;
    };
    strictDeps = true;
    CARGO_BUILD_TARGET = stdenv.hostPlatform.rust.rustcTarget;
    cargoExtraArgs = "--locked -p teka-cli";
    doCheck = stdenv.buildPlatform.canExecute stdenv.hostPlatform;
    TEKA_VM_NIXPKGS_REV = nixpkgsRev;
  }
  // lib.optionalAttrs (!portable) {
    TEKA_NIX_PACKAGE = "1";
  }
  // lib.optionalAttrs stdenv.hostPlatform.isDarwin {
    RUSTFLAGS = "-C link-arg=-Wl,-dead_strip_dylibs";
  };
  cargoArtifacts = craneLib.buildDepsOnly (common // { doCheck = false; });
  cargoChecks = {
    clippy = craneLib.cargoClippy (
      common
      // {
        inherit cargoArtifacts;
        nativeBuildInputs = [ pkg-config ];
        buildInputs = [ openssl ];
        cargoClippyExtraArgs = "--all-targets -- -D warnings";
      }
    );
    fmt = craneLib.cargoFmt {
      inherit (common) pname version src;
    };
  }
  // lib.optionalAttrs (advisoryDb != null) {
    audit = craneLib.cargoAudit {
      src = common.src;
      advisory-db = advisoryDb;
      pname = common.pname;
      version = common.version;
    };
  };
in
craneLib.buildPackage (
  common
  // {
    inherit cargoArtifacts;
    TEKA_GIT_REV = gitRev;
    nativeBuildInputs = [ installShellFiles ];
    checkInputs = [ openssl ];
    nativeCheckInputs = [
      pkg-config
      buildPackages.cacert
      buildPackages.gitMinimal
      bashInteractive
      fish
      zsh
      buildPackages.openssl
      buildPackages.osslsigncode
    ]
    ++ lib.optionals stdenv.hostPlatform.isLinux [
      buildPackages.cryptsetup
      buildPackages.dbus
      buildPackages.gnome-keyring
      buildPackages.sbsigntool
    ];
    postInstall = ''
      ${lib.optionalString (stdenv.hostPlatform.isDarwin && stdenv.hostPlatform.isAarch64) ''
        ln -s teka "$out/bin/teka-build-vm"
      ''}
      printf 'eval "$(%s completion bash)"\n' "$out/bin/teka" > teka.bash
      printf '%s completion fish | source\n' "$out/bin/teka" > teka.fish
      printf '#compdef teka\neval "$(%s completion zsh)"\nif [[ $funcstack[1] == _teka ]]; then\n  _teka "$@"\nfi\n' "$out/bin/teka" > teka.zsh
      installShellCompletion teka.{bash,fish,zsh}
    '';
    passthru = {
      inherit cargoChecks;
      versionString = common.version + lib.optionalString (gitRev != null) " (${gitRev})";
      clippy = cargoChecks.clippy;
    };
    meta = {
      description = "Composite CLI for Teka devices";
      mainProgram = "teka";
      platforms = lib.platforms.unix;
    };
  }
)
