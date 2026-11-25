# App images are Wayland-only compositors (Sway, Cage); do not pull Xwayland into closures.
final: prev:
let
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
}
