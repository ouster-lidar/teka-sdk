final: _:
let
  inherit (final) lib python3Packages;
  forImage =
    package: paths:
    package
    // {
      imageExcludePaths = map (path: "${lib.escapeRegex (baseNameOf package)}/${path}") paths;
    };
  pythonPaths = [
    "lib/python[^/]+/(idlelib|test|turtledemo)"
    "bin/(idle[0-9.]*|python[0-9.]*-config)"
  ];
  python = forImage python3Packages.python (
    pythonPaths ++ [ "lib/python[^/]+/config-[^/]+/libpython[^/]+[.]a" ]
  );
in
{
  # Keep the original derivations and store paths. The image builder trims its copies.
  tekaOverlay = {
    python = python // {
      withPackages =
        packages:
        let
          env = forImage (python3Packages.python.withPackages packages) (
            pythonPaths ++ [ "bin/numpy-config" ]
          );
        in
        env
        // {
          imageExcludePaths = python.imageExcludePaths ++ env.imageExcludePaths;
        };
    };
    numpy = forImage python3Packages.numpy [
      "lib/python[^/]+/site-packages/numpy(/[^/]+)*/tests"
      "bin/numpy-config"
    ];
    libimagequant = forImage (lib.getLib final.libimagequant) [ "lib/libimagequant[.]a" ];
    isocodes = forImage final.isocodes [ "share/locale" ];
  };
}
