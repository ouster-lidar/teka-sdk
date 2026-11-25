# App images are Wayland-only compositors (Sway, Cage); do not pull Xwayland into closures.
final: prev:
let
  inherit (final) lib;
  disableX = {
    enableXWayland = false;
  };
in
{
  # App launchers start a private session bus without X11 or systemd activation.
  dbus-session = prev.dbus.override {
    enableSystemd = false;
    x11Support = false;
  };
  wlroots_0_20 = prev.wlroots_0_20.override disableX;
  sway = prev.sway.override (disableX // { dbus = final.dbus-session; });

  # DMA-BUF capture for kiosks that present the same frames on another output.
  cage-capture = final.cage.overrideAttrs (old: {
    postPatch = (old.postPatch or "") + ''
      substituteInPlace cage.c \
        --replace-fail '#include <wlr/types/wlr_screencopy_v1.h>' \
        $'#include <wlr/types/wlr_screencopy_v1.h>\n#include <wlr/types/wlr_ext_image_capture_source_v1.h>\n#include <wlr/types/wlr_ext_image_copy_capture_v1.h>' \
        --replace-fail 'if (!wlr_screencopy_manager_v1_create(server.wl_display)) {' \
        'if (!wlr_ext_output_image_capture_source_manager_v1_create(server.wl_display, 1) ||
             !wlr_ext_image_copy_capture_manager_v1_create(server.wl_display, 1) ||
             !wlr_screencopy_manager_v1_create(server.wl_display)) {'
    '';
  });

  # Allow borderless viewers to omit libdecor from their runtime closures.
  glfw-kiosk = final.glfw.overrideAttrs (old: {
    postPatch = old.postPatch + ''
      substituteInPlace src/wl_init.c \
        --replace-fail '"${lib.getLib final.libdecor}/lib/libdecor-0.so.0"' '"libdecor-0.so.0"'
    '';
  });

  pythonPackagesExtensions = prev.pythonPackagesExtensions ++ [
    (_: pythonPrev: {
      ouster-sdk-kiosk = pythonPrev.ouster-sdk.overridePythonAttrs (old: {
        buildInputs =
          let
            isGlfw = input: lib.getName input == "glfw";
          in
          assert lib.assertMsg (lib.any isGlfw old.buildInputs) "Ouster SDK must link against the kiosk GLFW";
          map (input: if isGlfw input then final.glfw-kiosk else input) old.buildInputs;
      });
    })
  ];
}
