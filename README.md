# gpui-vlc

libVLC video playback inside [GPUI](https://gpui.rs) windows, using the same
presentation path VLC itself uses: hardware decode, no frame copies through
the application, and ordinary GPUI elements drawn over the picture.

Linux/Wayland with libVLC 3.0.x only, for now.

```rust
use std::{path::Path, rc::Rc};

// The window must be transparent: the video shows through from underneath.
let options = WindowOptions {
    window_background: WindowBackgroundAppearance::Transparent,
    ..Default::default()
};

// With the window:
let player = Rc::new(gpui_vlc::Player::new(window, cx)?);
player.open(Path::new("/path/to/video.mkv"))?;
player.play();

// In render(): a normal element. Children painted after it overlay the video.
div().size_full().child(gpui_vlc::video(&player).size_full())
```

`Player` covers play, pause, stop, seek, time, duration and volume.

## Try it

```sh
sudo pacman -S --needed libvlc vlc-plugins-base vlc-plugin-ffmpeg \
    vlc-plugins-video-output vlc-plugin-pulse vlc-plugin-freetype
cargo run --release --example player -- /path/to/video.mkv
```

Space pauses, left/right seek 5 s, click the bar to seek, `q` quits. Set
`GPUI_VLC_ARGS="--verbose=2"` to see which decoder and output VLC picked;
with hardware decode working the log names `gpui_window`, `egl_wl`,
`glconv_vaapi_wl` and the `vaapi` hw decoder.

Build requirements: libVLC 3.0 with its plugin headers (`vlc-plugin.pc`),
`wayland-client`, `wayland-protocols`, `wayland-scanner` and a C compiler.

## How it works

```
VA-API decode ─▶ dmabuf ─▶ VLC GL output (EGL on Wayland) ─▶ wl_subsurface ─┐
                                                                            ├─▶ compositor
GPUI (Vulkan) ─▶ window surface, transparent where the picture is ──────────┘
```

The crate creates a `wl_subsurface` below the GPUI window and hands it to VLC
through a tiny VLC window-provider plugin that `build.rs` compiles. VLC's
stock Wayland output and VA-API interop then run unmodified. GPUI only
positions the surface and paints the letterbox bars.

[docs/DESIGN.md](docs/DESIGN.md) has the full story: why it is built this
way, what was learned along the way, which VLC internals it leans on, and
notes on packaging and other platforms.

## Using it from an application

- **The plugin must be findable at run time.** It is looked for in
  `$GPUI_VLC_PLUGIN_DIR`, then `vlc-plugins/` beside the executable, then the
  Cargo build directory (which only exists on the build machine). For a
  shipped app, copy `libgpui_window_plugin.so` from
  `gpui_vlc::BUILT_PLUGIN_DIR` to one of the first two, or into VLC's own
  plugin tree.
- **`xattr` patch.** gpui 0.2.2 depends on an `xattr` release that no longer
  builds against current `libc`. Until gpui moves on, copy the
  `[patch.crates-io]` entry and `patches/xattr` into your workspace.

## Limits

- Wayland only; X11, macOS and Windows are not implemented (see the design
  notes for how they would work).
- Video stalls while the surface is not visible, because VLC 3 paces itself
  on compositor frame callbacks. Stock VLC 3 on Wayland behaves the same.
- Tied to VLC 3.0.x: it relies on that series' plugin ABI and on one
  non-public detail of libvlc. VLC 4 will need a port.
- One video element per player, one libVLC instance per player.

## License

MIT. libVLC itself is LGPL-2.1-or-later and is linked dynamically; the
window plugin is compiled against VLC's LGPL plugin headers.
