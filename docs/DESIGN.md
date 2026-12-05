# Design notes

What this crate does, why, and what was learned building it. Everything
under "Verified" was observed on Arch Linux with VLC 3.0.24, gpui 0.2.2,
Mesa radeonsi, under Hyprland and headless sway. Everything else is marked
as untested.

## The goal

Play video in a GPUI application with libVLC as the engine, as efficiently
as a standalone player: VLC's hardware decoding intact, and no copying of
frames to get them on screen.

## Why not put frames in a GPUI texture

The obvious libVLC route is `libvlc_video_set_callbacks`: VLC hands you each
decoded frame in CPU memory and you upload it. That forces a GPU→CPU
download after hardware decode and a CPU→GPU upload into GPUI, per frame.
It is the bodge this crate exists to avoid.

GPUI on Linux offers no way to import an external GPU texture or dmabuf into
its renderer, so even VLC 4's GPU output callbacks would need a GPUI change.

## The approach: let VLC present, under the window

Real players on Wayland give the compositor the decoded buffers directly.
This crate does the same, and keeps GPUI out of the video path entirely:

1. Take the `wl_display` and `wl_surface` of the GPUI window from its
   `raw-window-handle` implementation.
2. Create a `wl_subsurface` of that surface, placed **below** it,
   desynchronised, with an empty input region and a `wp_viewport`.
3. Give that surface to VLC as its output window.
4. Open the GPUI window with a transparent background and paint nothing
   where the picture is.

VLC then runs its normal Wayland pipeline: VA-API decode, zero-copy import
into its GL output (`glconv_vaapi_wl`), `eglSwapBuffers` on the subsurface.
The compositor blends the GPUI surface on top, so GPUI elements can overlay
the video with ordinary alpha.

Placing the video below rather than above the UI is what makes overlays
possible; the price is the transparent window.

## Getting a Wayland surface into libVLC 3

libVLC 3's public embedding API covers X11 (`set_xwindow`), Win32
(`set_hwnd`) and macOS (`set_nsobject`). There is no Wayland call.

Inside VLC, though, a Wayland surface is a first-class window type
(`VOUT_WINDOW_TYPE_WAYLAND`); it is how VLC's own Qt interface embeds video.
Windows come from "vout window" plugin modules. So `csrc/gpui_window_plugin.c`
is such a module, about 90 lines, which returns our surface.

Two things connect the host and the plugin:

- **Loading.** VLC 3 only loads plugins from disk, so the module is a
  separate `.so` found through `VLC_PLUGIN_PATH`. It cannot be registered
  from inside the application binary.
- **Passing the surface.** The host sets two variables on the media player
  object: `gpui-video-surface` (a pointer to the shared struct in
  `csrc/gv_surface.h`) and `window` = `gpui`. The window object VLC creates
  inherits both, so the right module is chosen and it finds its surface.
  Setting `window` also means VLC never falls back to opening a top-level
  window of its own.

## Things learned the hard way

**`--window` is not a libVLC option.** Passing `--window=gpui` to
`libvlc_new` fails. `window` is a variable on the media player, which is
what `libvlc_media_player_set_xwindow` sets internally.

**VLC 3's Wayland GL output sizes its buffer to the picture, not the
window.** On a resize it computes the placed picture rectangle, resizes the
EGL window to that size, and still applies the placement offset as a GL
viewport. If the window's aspect differs from the video's, the result is a
shifted, stretched picture. The fix is to never ask VLC to letterbox: the
subsurface is always exactly the picture rectangle, fitted and centred by
the host, and GPUI paints the bars. This also means the surface the
compositor sees is exactly the video, with no baked-in bars.

**The video's size arrives late and on another thread.** The plugin learns
the display size (aspect-corrected) from the window request VLC makes on its
output thread. The host re-fits the surface there and then, and wakes the
GPUI thread through a channel, because a subsurface position only takes
effect when the parent surface commits.

**Scale factors need `wp_viewport`.** VLC 3 never sets a buffer scale. The
host reports the size in device pixels and maps it to the logical rectangle
with the viewport, which also handles fractional scales.

**Keep foreign Wayland objects off GPUI's queue.** Everything the host
creates lives on a private event queue of GPUI's connection, so GPUI's
dispatcher never sees objects it does not know. The queue is drained on each
layout.

**Inherent methods and `raw-window-handle`.** `Window::window_handle()` in
GPUI returns GPUI's own handle and shadows the trait method; call
`HasWindowHandle::window_handle(window)` explicitly for the raw one.

## Verified

- H.264 1080p60 and 10-bit HEVC 1080p play with the `vaapi` hardware decoder
  and `glconv_vaapi_wl` (confirmed in VLC's log).
- Roughly 5-9 % of one core in a debug build, no late frames in steady
  playback.
- Seek, pause, resize while paused, fractional scale 1.5, GPUI overlays on
  the picture, and clean shutdown on window close.

Not verified: other codecs, multiple players in one window, compositors
other than Hyprland and sway, HDR.

## API stability

Non-public things this depends on:

- **The media player is a `vlc_object_t`.** The host casts
  `libvlc_media_player_t*` and calls `var_Create`/`var_SetAddress` on it.
  The layout is in a private VLC header. It has held throughout 3.0.x and is
  how libvlc's own embedding calls work, but nothing promises it. It could
  be avoided by having the plugin look the surface up in a registry exported
  by the host, at the cost of matching outputs to players.
- **The buffer-sizing behaviour described above.** Observed, not contracted.

Public but not stable across major versions:

- **The VLC plugin API.** Headers and `vlc-plugin.pc` are installed for
  out-of-tree plugins. The ABI is fixed within 3.0.x; VLC 4 reshapes the
  window module interface.
- **GPUI**, which is pre-1.0. Only public API is used.

Stable: every libvlc function called from Rust, `wl_subsurface`,
`wp_viewporter`, and private event queues on a shared connection.

## Shipping an application (untested)

The plugin is one small `.so` depending only on `libvlccore`. In an AppImage
or Flatpak you bundle VLC anyway, and the plugin is one more file in its
plugin tree; that also pins the VLC version, which removes the ABI risk.

- Install the plugin under the bundled VLC's `plugins/video_output/` and
  run `vlc-cache-gen` at package build time.
- Flatpak: VLC built as a module; `--socket=wayland`, `--device=dri`,
  `--socket=pulseaudio`. Hardware decode depends on the runtime's GL/VA-API
  driver and codec extensions, which is where the effort is likely to go.
- AppImage: do not bundle Mesa, libva or `libwayland-client`. They must come
  from the host, and the Wayland library must be the single copy GPUI uses.
- Some VLC plugins are GPL; which ones you bundle decides what your
  application's license can be.

## Other platforms (untested)

- **macOS:** `libvlc_media_player_set_nsobject` with an `NSView` stacked
  under GPUI's Metal view, using the same transparent-window idea. Whether
  GPUI's layer composites cleanly over a view beneath it is the first thing
  to check.
- **Windows:** `libvlc_media_player_set_hwnd` with a child window gives
  playback and D3D11 decode, but a child `HWND` always draws above its
  parent's content, so GPUI could not overlay the picture. Overlays would
  need VLC 4's `libvlc_video_set_output_callbacks` and a way to get that
  texture under GPUI's content.
- **X11:** `libvlc_media_player_set_xwindow` with a child window, with the
  same overlay limitation as Windows.

## Layout

| Path | What |
| --- | --- |
| `src/lib.rs` | `Player`, the `video` element, libvlc bindings |
| `csrc/gv_host.c` | Subsurface, viewport, picture fitting (linked into the crate) |
| `csrc/gpui_window_plugin.c` | The VLC window-provider plugin |
| `csrc/gv_surface.h` | Struct shared by the two |
| `build.rs` | Generates viewporter bindings, builds both C parts |
| `examples/player.rs` | A small player with transport controls |
| `patches/xattr` | Build fix for a stale gpui dependency |
