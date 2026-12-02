{
  nixpkgs,
  crane,
  rustsecAdvisoryDb,
  tekaFor,
}:
let
  sdkNixpkgs = nixpkgs;
  supportedSystems = [
    "x86_64-linux"
    "aarch64-linux"
  ];
in
{
  self,
  apps,
  nixpkgs ? sdkNixpkgs,
  systems ? supportedSystems,
  audit ? false,
  overlays ? [ ],
}:
let
  inherit (nixpkgs) lib;
  # The app catalog is available before Nix fetches the package inputs.
  versionNumber = "(0|[1-9][0-9]*)";
  prereleaseId = "(${versionNumber}|[0-9]*[a-zA-Z-][0-9a-zA-Z-]*)";
  readApp =
    {
      package,
      modules ? [ ],
      imageCheck ? (_: ""),
    }:
    let
      manifest = builtins.dirOf package + "/manifest.json";
      data = builtins.fromJSON (builtins.readFile manifest);
      id = data.id or (throw "Missing id in ${toString manifest}");
      version = data.version or (throw "Missing version in ${toString manifest}");
    in
    assert builtins.pathExists manifest || throw "Missing ${toString manifest}";
    assert
      (builtins.isString id && builtins.match "[a-z0-9][a-z0-9_-]{0,63}" id != null && id != "default")
      || throw "Invalid id in ${toString manifest}";
    assert
      (
        builtins.isString version
        && builtins.stringLength version <= 64
        &&
          builtins.match "${versionNumber}\\.${versionNumber}\\.${versionNumber}(-${prereleaseId}(\\.${prereleaseId})*)?" version
          != null
      )
      || throw "Invalid version in ${toString manifest}";
    {
      name = id;
      value = {
        inherit
          package
          modules
          imageCheck
          manifest
          version
          ;
        fullVersion = "${version}+${buildId}";
      };
    };
  appsById = builtins.listToAttrs (
    map (app: readApp (if builtins.isPath app then { package = app; } else app)) apps
  );
  appNames = builtins.attrNames appsById;
  artifactBase = id: target: "${id}-${target}-v${appsById.${id}.fullVersion}";
  buildId =
    let
      shortRev = self.shortRev or "";
      dirtyRev = builtins.replaceStrings [ "-dirty" ] [ "" ] (self.dirtyShortRev or "");
      rev =
        if shortRev != "" && shortRev != "0000000" then
          shortRev
        else if dirtyRev != "" then
          dirtyRev
        else
          "0000000";
      hash = builtins.substring 0 7 (builtins.hashString "sha256" (self.narHash or ""));
      id = "${self.lastModifiedDate or "19700101000000"}.g${rev}.n${hash}";
    in
    assert lib.assertMsg (
      builtins.match "[0-9]{14}\\.g[0-9a-f]+\\.n[0-9a-f]{7}" id != null
    ) "Malformed app build ID '${id}'";
    id;
  forSystems = lib.genAttrs systems;
  appOverlay =
    final: prev:
    let
      suitesparse = final.suitesparse.overrideAttrs (old: {
        # Ceres uses CHOLMOD and SPQR. GraphBLAS retains the compiler toolchain.
        # TODO: Revisit this override when nixpkgs can keep the compiler out of
        # the Ceres runtime closure: https://github.com/NixOS/nixpkgs/pull/486083
        cmakeFlags = old.cmakeFlags ++ [
          (lib.cmakeFeature "SUITESPARSE_ENABLE_PROJECTS" "suitesparse_config;amd;camd;ccolamd;colamd;cholmod;spqr")
        ];
      });
      ceres-solver = final.ceres-solver.override { inherit suitesparse; };
      ouster-sdk = final.ouster-sdk.override { inherit ceres-solver; };
    in
    {
      teka-app-api-js = final.buildPackages.callPackage ../packages/teka-app-api-js { };
      xterm-web = final.callPackage ../packages/xterm.nix { };
      pythonPackagesExtensions = prev.pythonPackagesExtensions ++ [
        (_: pythonPrev: {
          ouster-sdk = pythonPrev.ouster-sdk.override { inherit ouster-sdk; };
        })
      ];
    };
  waylandOverlay = import ./overlays/wayland-compositors-overlay.nix;
  imageRuntimeOverlay = import ./overlays/image-runtime.nix;
  crossOverlay = import ./overlays/cross.nix;

  packageSets = forSystems (
    buildSystem:
    forSystems (
      targetSystem:
      let
        isCross = buildSystem != targetSystem;
      in
      import nixpkgs (
        {
          localSystem = buildSystem;
          config.allowUnfree = true;
          overlays = [
            appOverlay
          ]
          ++ overlays
          ++ [
            waylandOverlay
            imageRuntimeOverlay
          ]
          ++ lib.optional isCross crossOverlay;
        }
        // lib.optionalAttrs isCross { crossSystem = targetSystem; }
      )
    )
  );

  packageFor =
    id: buildSystem: targetSystem:
    let
      pkgs = packageSets.${buildSystem}.${targetSystem};
      app = appsById.${id};
      inherit (app) version;
      basename = artifactBase id targetSystem;
      artifact = "${basename}.raw";
      image = lib.makeOverridable (
        {
          modules ? [ ],
        }:
        let
          teka = import ./app-scope.nix {
            name = id;
            inherit pkgs artifact buildId;
            inherit (app) manifest version;
            modules = app.modules ++ modules;
            advisoryDb = if audit then rustsecAdvisoryDb else null;
            inherit crane;
          };
        in
        (pkgs.newScope { inherit teka; }) app.package { }
      ) { };
      tpkFileName = "${basename}.tpk";
      arch = lib.removeSuffix "-linux" targetSystem;
    in
    pkgs.buildPackages.runCommand "${id}-${targetSystem}-tpk"
      {
        pname = id;
        inherit version;
        __structuredAttrs = true;
        # Package members contain the signed image and its complete runtime closure.
        unsafeDiscardReferences.out = true;
        nativeBuildInputs = [
          pkgs.buildPackages.jq
          (tekaFor buildSystem)
        ];
        passthru = { inherit image tpkFileName; };
      }
      ''
        raw=${lib.escapeShellArg "${image}/${artifact}"}
        jq -n \
          --arg arch ${lib.escapeShellArg arch} \
          --arg version ${lib.escapeShellArg app.fullVersion} \
          --arg id ${lib.escapeShellArg id} \
          --arg root_hash "$(cat ${lib.escapeShellArg "${image}/${basename}.roothash"})" \
          '{format:1,arch:$arch,components:[{type:"app",id:$id,version:$version,root_hash:$root_hash,image:{path:($id+".raw")}}]}' >manifest.json
        mkdir -p "$out"
        teka tpk pack --manifest manifest.json \
          --member ${lib.escapeShellArg "${id}.raw"}="$raw" \
          --private-key ${./dev-keys/apps.key} --certificate ${./dev-keys/apps.pem} \
          --output "$out/${tpkFileName}"
      '';

  appPackages = lib.genAttrs appNames (
    id: forSystems (buildSystem: forSystems (packageFor id buildSystem))
  );

  defaultTarget = if lib.elem "aarch64-linux" systems then "aarch64-linux" else lib.head systems;
  packagesFor =
    buildSystem:
    let
      packages = lib.mapAttrs (
        _: byBuilder:
        let
          targets = byBuilder.${buildSystem};
        in
        targets.${defaultTarget}.overrideAttrs (old: {
          passthru = old.passthru // {
            inherit targets;
          };
        })
      ) appPackages;
    in
    packages
    // lib.optionalAttrs (lib.length appNames == 1) {
      default = packages.${lib.head appNames};
    };

  mkRawCheck = import ./image-check.nix;

  checksFor =
    buildSystem:
    let
      pkgs = packageSets.${buildSystem}.${buildSystem};
      imageCheck =
        id: targetSystem:
        let
          name = if buildSystem == targetSystem then id else "${id}-cross-${targetSystem}";
          app = appsById.${id};
          image = appPackages.${id}.${buildSystem}.${targetSystem}.image;
        in
        lib.nameValuePair name (mkRawCheck {
          inherit pkgs targetSystem buildId;
          inherit (app) manifest imageCheck;
          checkName = "app-image-check-${name}";
          serviceName = id;
          imageVersion = app.version;
          raw = "${image}/${artifactBase id targetSystem}.raw";
        });
      entries = lib.concatMap (id: map (imageCheck id) systems) appNames;
      checks = builtins.listToAttrs entries;
    in
    assert lib.assertMsg (
      lib.length entries == lib.length (lib.attrNames checks)
    ) "Duplicate app check names for ${buildSystem}";
    checks;
in
assert builtins.length apps == builtins.length appNames || throw "Duplicate app ID";
assert
  (systems != [ ] && builtins.all (system: builtins.elem system supportedSystems) systems)
  || throw "Teka app builders and targets must be x86_64-linux or aarch64-linux";
assert
  builtins.length (builtins.attrNames (builtins.groupBy (system: system) systems))
  == builtins.length systems
  || throw "Duplicate Teka app systems";
{
  teka.lib.linkFarm = system: nixpkgs.legacyPackages.${system}.linkFarm;
  teka.apps = builtins.mapAttrs (_: app: {
    path =
      let
        root = toString (self.outPath or "");
        dir = toString (builtins.dirOf app.package);
        prefix = root + "/";
        prefixLength = builtins.stringLength prefix;
      in
      if root == "" then
        null
      else if dir == root then
        "."
      else if builtins.substring 0 prefixLength dir == prefix then
        builtins.unsafeDiscardStringContext (builtins.substring prefixLength (-1) dir)
      else
        null;
  }) appsById;
  packages =
    forSystems packagesFor
    // lib.optionalAttrs (lib.elem "aarch64-linux" systems) {
      aarch64-darwin = packagesFor "aarch64-linux";
    };
  checks = forSystems checksFor;
}
