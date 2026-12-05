//! libVLC playback inside a [GPUI](https://gpui.rs) window, without copying
//! frames through the application.
//!
//! VLC renders into a Wayland subsurface stacked *below* the GPUI window,
//! using its own EGL output and hardware decode interop. GPUI leaves the
//! picture rectangle transparent, so anything it draws there is composited
//! over the video. See `docs/DESIGN.md` in the repository for the details.
//!
//! ```no_run
//! # use std::{path::Path, rc::Rc};
//! # use gpui::{prelude::*, div, App, Window, WindowBackgroundAppearance, WindowOptions};
//! # fn open(cx: &mut App) {
//! let options = WindowOptions {
//!     // Required: the video shows through the window from underneath.
//!     window_background: WindowBackgroundAppearance::Transparent,
//!     ..Default::default()
//! };
//! # let _ = options;
//! # }
//! # fn build(window: &mut Window, cx: &mut App) -> Result<(), gpui_vlc::Error> {
//! let player = Rc::new(gpui_vlc::Player::new(window, cx)?);
//! player.open(Path::new("/path/to/video.mkv"))?;
//! player.play();
//!
//! // In `render`: the element can be styled and overlaid like any other.
//! let element = div().size_full().child(gpui_vlc::video(&player).size_full());
//! # let _ = element; Ok(())
//! # }
//! ```
//!
//! Only Wayland with libVLC 3.0.x is supported.

#[cfg(not(target_os = "linux"))]
compile_error!("gpui-vlc currently only supports Linux (Wayland)");

use std::{
    ffi::{CString, c_char, c_int, c_void},
    fmt,
    path::{Path, PathBuf},
    ptr::NonNull,
    rc::Rc,
    sync::Once,
    time::Duration,
};

use futures::{
    StreamExt,
    channel::mpsc::{UnboundedSender, unbounded},
};
use gpui::{App, Bounds, Canvas, Pixels, Task, Window, canvas, fill, point, px, rgb, size};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};

#[link(name = "vlc")]
unsafe extern "C" {
    fn libvlc_new(argc: c_int, argv: *const *const c_char) -> *mut c_void;
    fn libvlc_release(instance: *mut c_void);
    fn libvlc_media_new_path(instance: *mut c_void, path: *const c_char) -> *mut c_void;
    fn libvlc_media_new_location(instance: *mut c_void, mrl: *const c_char) -> *mut c_void;
    fn libvlc_media_release(media: *mut c_void);
    fn libvlc_media_player_new(instance: *mut c_void) -> *mut c_void;
    fn libvlc_media_player_set_media(mp: *mut c_void, media: *mut c_void);
    fn libvlc_media_player_release(mp: *mut c_void);
    fn libvlc_media_player_play(mp: *mut c_void) -> c_int;
    fn libvlc_media_player_set_pause(mp: *mut c_void, pause: c_int);
    fn libvlc_media_player_pause(mp: *mut c_void);
    fn libvlc_media_player_stop(mp: *mut c_void);
    fn libvlc_media_player_is_playing(mp: *mut c_void) -> c_int;
    fn libvlc_media_player_has_vout(mp: *mut c_void) -> u32;
    fn libvlc_media_player_get_time(mp: *mut c_void) -> i64;
    fn libvlc_media_player_set_time(mp: *mut c_void, ms: i64);
    fn libvlc_media_player_get_length(mp: *mut c_void) -> i64;
    fn libvlc_audio_get_volume(mp: *mut c_void) -> c_int;
    fn libvlc_audio_set_volume(mp: *mut c_void, volume: c_int) -> c_int;
}

#[repr(C)]
struct GvSurface {
    _opaque: [u8; 0],
}

// csrc/gv_host.c
unsafe extern "C" {
    fn gv_surface_create(
        display: *mut c_void,
        parent: *mut c_void,
        wake: extern "C" fn(*mut c_void),
        wake_data: *mut c_void,
    ) -> *mut GvSurface;
    fn gv_surface_attach(surface: *mut GvSurface, media_player: *mut c_void);
    fn gv_surface_set_container(
        surface: *mut GvSurface,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        scale: f64,
        out: *mut [c_int; 4],
    ) -> bool;
    fn gv_surface_destroy(surface: *mut GvSurface);
}

/// File name of the VLC window-provider plugin this crate builds.
pub const PLUGIN_FILE_NAME: &str = "libgpui_window_plugin.so";

/// Directory holding the plugin as built alongside this crate. Packagers can
/// copy [`PLUGIN_FILE_NAME`] from here; see [`Player::new`] for where it is
/// looked up at run time.
pub const BUILT_PLUGIN_DIR: &str = env!("GPUI_VLC_BUILT_PLUGIN_DIR");

/// Why a [`Player`] could not be created or a media opened.
#[derive(Debug)]
pub enum Error {
    /// The window is not a Wayland window.
    NotWayland,
    /// The compositor lacks `wl_subcompositor` or `wp_viewporter`.
    MissingWaylandProtocol,
    /// `libvlc_new` failed; usually VLC's plugins are missing or an argument
    /// was rejected.
    LibVlcInit,
    /// libVLC could not create the media player.
    MediaPlayer,
    /// The path or MRL could not be turned into a media.
    InvalidMedia,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::NotWayland => "gpui-vlc only supports Wayland windows",
            Error::MissingWaylandProtocol => {
                "the compositor lacks wl_subcompositor or wp_viewporter"
            }
            Error::LibVlcInit => "libvlc could not be initialized",
            Error::MediaPlayer => "libvlc could not create a media player",
            Error::InvalidMedia => "invalid media path or location",
        })
    }
}

impl std::error::Error for Error {}

type Wake = UnboundedSender<()>;

/// Called on a VLC thread when a video output opens.
extern "C" fn wake(data: *mut c_void) {
    let _ = unsafe { &*(data as *const Wake) }.unbounded_send(());
}

fn plugin_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("GPUI_VLC_PLUGIN_DIR") {
        return dir.into();
    }
    let beside_exe = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("vlc-plugins")));
    match beside_exe {
        Some(dir) if dir.join(PLUGIN_FILE_NAME).exists() => dir,
        _ => BUILT_PLUGIN_DIR.into(),
    }
}

/// A libVLC media player whose video is presented under a GPUI window.
///
/// Show it with [`video`]. Dropping the player stops playback and removes
/// the video surface.
pub struct Player {
    instance: NonNull<c_void>,
    mp: NonNull<c_void>,
    surface: NonNull<GvSurface>,
    wake: *mut Wake,
    _repaint: Task<()>,
}

impl Player {
    /// Create a player for `window`, which must have been opened with
    /// [`gpui::WindowBackgroundAppearance::Transparent`].
    ///
    /// libVLC must be able to find this crate's window plugin. It is looked
    /// for, in order, in `$GPUI_VLC_PLUGIN_DIR`, in `vlc-plugins/` beside the
    /// executable, and in [`BUILT_PLUGIN_DIR`]; that directory is added to
    /// `VLC_PLUGIN_PATH`. Installing the plugin into VLC's own plugin tree
    /// works too.
    pub fn new(window: &mut Window, cx: &mut App) -> Result<Self, Error> {
        Self::with_args(window, cx, &[])
    }

    /// Like [`Player::new`], passing extra command-line style options to
    /// libVLC (for example `--verbose=2` or `--no-audio`).
    pub fn with_args(window: &mut Window, cx: &mut App, args: &[&str]) -> Result<Self, Error> {
        let (
            Ok(RawWindowHandle::Wayland(wl_window)),
            Ok(RawDisplayHandle::Wayland(wl_display)),
        ) = (
            HasWindowHandle::window_handle(window).map(|h| h.as_raw()),
            HasDisplayHandle::display_handle(window).map(|h| h.as_raw()),
        )
        else {
            return Err(Error::NotWayland);
        };

        static PLUGIN_PATH: Once = Once::new();
        PLUGIN_PATH.call_once(|| {
            let mut path = plugin_dir().into_os_string();
            if let Some(existing) = std::env::var_os("VLC_PLUGIN_PATH") {
                path.push(":");
                path.push(existing);
            }
            // SAFETY: GPUI windows are created on the main thread; nothing
            // else in this crate reads the environment concurrently.
            unsafe { std::env::set_var("VLC_PLUGIN_PATH", path) };
        });

        let args: Vec<CString> = ["--no-video-title-show"]
            .iter()
            .chain(args)
            .filter_map(|arg| CString::new(*arg).ok())
            .collect();
        let argv: Vec<*const c_char> = args.iter().map(|arg| arg.as_ptr()).collect();

        let (tx, mut rx) = unbounded();
        let wake_data = Box::into_raw(Box::new(tx));

        // SAFETY: the display and surface pointers come from the live GPUI
        // window, which outlives the player's use of them as long as the
        // player is dropped before the window is destroyed.
        let (instance, mp, surface) = unsafe {
            let cleanup = |instance: Option<NonNull<c_void>>,
                           surface: Option<NonNull<GvSurface>>| {
                if let Some(surface) = surface {
                    gv_surface_destroy(surface.as_ptr());
                }
                if let Some(instance) = instance {
                    libvlc_release(instance.as_ptr());
                }
                drop(Box::from_raw(wake_data));
            };

            let Some(instance) = NonNull::new(libvlc_new(argv.len() as c_int, argv.as_ptr()))
            else {
                cleanup(None, None);
                return Err(Error::LibVlcInit);
            };
            let Some(surface) = NonNull::new(gv_surface_create(
                wl_display.display.as_ptr(),
                wl_window.surface.as_ptr(),
                wake,
                wake_data.cast(),
            )) else {
                cleanup(Some(instance), None);
                return Err(Error::MissingWaylandProtocol);
            };
            let Some(mp) = NonNull::new(libvlc_media_player_new(instance.as_ptr())) else {
                cleanup(Some(instance), Some(surface));
                return Err(Error::MediaPlayer);
            };
            gv_surface_attach(surface.as_ptr(), mp.as_ptr());
            (instance, mp, surface)
        };

        // When VLC opens a video output the picture size becomes known and
        // the surface moves, which only takes effect once the window commits.
        let handle = Window::window_handle(window);
        let repaint = cx.spawn(async move |cx| {
            while rx.next().await.is_some() {
                if handle.update(cx, |_, window, _| window.refresh()).is_err() {
                    break;
                }
            }
        });

        Ok(Self { instance, mp, surface, wake: wake_data, _repaint: repaint })
    }

    /// Load a local file. Call [`Player::play`] to start it.
    pub fn open(&self, path: &Path) -> Result<(), Error> {
        let path = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| Error::InvalidMedia)?;
        self.set_media(unsafe { libvlc_media_new_path(self.instance.as_ptr(), path.as_ptr()) })
    }

    /// Load a media resource locator, such as an `https://` or `rtsp://` URL.
    pub fn open_location(&self, mrl: &str) -> Result<(), Error> {
        let mrl = CString::new(mrl).map_err(|_| Error::InvalidMedia)?;
        self.set_media(unsafe { libvlc_media_new_location(self.instance.as_ptr(), mrl.as_ptr()) })
    }

    fn set_media(&self, media: *mut c_void) -> Result<(), Error> {
        if media.is_null() {
            return Err(Error::InvalidMedia);
        }
        unsafe {
            libvlc_media_player_set_media(self.mp.as_ptr(), media);
            libvlc_media_release(media);
        }
        Ok(())
    }

    /// Start or resume playback.
    pub fn play(&self) {
        unsafe { libvlc_media_player_play(self.mp.as_ptr()) };
    }

    /// Pause playback.
    pub fn pause(&self) {
        unsafe { libvlc_media_player_set_pause(self.mp.as_ptr(), 1) };
    }

    /// Pause if playing, resume if paused.
    pub fn toggle_pause(&self) {
        unsafe { libvlc_media_player_pause(self.mp.as_ptr()) };
    }

    /// Stop playback and close the video output.
    pub fn stop(&self) {
        unsafe { libvlc_media_player_stop(self.mp.as_ptr()) };
    }

    pub fn is_playing(&self) -> bool {
        unsafe { libvlc_media_player_is_playing(self.mp.as_ptr()) != 0 }
    }

    /// Whether VLC currently has a video output on the surface.
    pub fn has_video(&self) -> bool {
        unsafe { libvlc_media_player_has_vout(self.mp.as_ptr()) > 0 }
    }

    /// Current playback position.
    pub fn time(&self) -> Duration {
        let ms = unsafe { libvlc_media_player_get_time(self.mp.as_ptr()) };
        Duration::from_millis(ms.max(0) as u64)
    }

    /// Length of the media; zero while unknown.
    pub fn duration(&self) -> Duration {
        let ms = unsafe { libvlc_media_player_get_length(self.mp.as_ptr()) };
        Duration::from_millis(ms.max(0) as u64)
    }

    /// Jump to a position.
    pub fn seek(&self, to: Duration) {
        unsafe { libvlc_media_player_set_time(self.mp.as_ptr(), to.as_millis() as i64) };
    }

    /// Audio volume in percent (100 is nominal).
    pub fn volume(&self) -> u32 {
        unsafe { libvlc_audio_get_volume(self.mp.as_ptr()) }.max(0) as u32
    }

    pub fn set_volume(&self, percent: u32) {
        unsafe { libvlc_audio_set_volume(self.mp.as_ptr(), percent as c_int) };
    }

    /// Give the video an area of the window, in logical window coordinates.
    /// Returns the rectangle the picture occupies inside it, and whether the
    /// window must present a frame for a move to take effect.
    ///
    /// [`video`] calls this for you; use it directly only when writing a
    /// custom element.
    pub fn set_container(&self, area: Bounds<Pixels>, scale: f32) -> (Bounds<Pixels>, bool) {
        let mut out = [0; 4];
        let moved = unsafe {
            gv_surface_set_container(
                self.surface.as_ptr(),
                f32::from(area.origin.x) as f64,
                f32::from(area.origin.y) as f64,
                f32::from(area.size.width) as f64,
                f32::from(area.size.height) as f64,
                scale as f64,
                &mut out,
            )
        };
        let [x, y, w, h] = out.map(|v| px(v as f32));
        (Bounds::new(point(x, y), size(w, h)), moved)
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            // Releasing the player tears down its video output, which is the
            // last user of the surface.
            libvlc_media_player_stop(self.mp.as_ptr());
            libvlc_media_player_release(self.mp.as_ptr());
            gv_surface_destroy(self.surface.as_ptr());
            drop(Box::from_raw(self.wake));
            libvlc_release(self.instance.as_ptr());
        }
    }
}

/// An element showing `player`'s video, scaled to fit with black bars.
///
/// The video is not a GPUI texture. The element positions the subsurface,
/// paints the bars, and leaves the picture rectangle unpainted so the video
/// shows through; elements painted after it appear over the video. One
/// player should be shown by one element at a time.
pub fn video(player: &Rc<Player>) -> Canvas<Bounds<Pixels>> {
    let player = player.clone();
    let has_video = player.has_video();
    canvas(
        move |area, window, _cx| {
            let (picture, moved) = player.set_container(area, window.scale_factor());
            if moved {
                window.request_animation_frame();
            }
            picture
        },
        move |area, picture, window, _cx| {
            let black = rgb(0x000000);
            if !has_video {
                window.paint_quad(fill(area, black));
                return;
            }
            let (a0, a1) = (area.origin, area.bottom_right());
            let (p0, p1) = (picture.origin, picture.bottom_right());
            for bar in [
                Bounds::from_corners(a0, point(a1.x, p0.y)),
                Bounds::from_corners(point(a0.x, p1.y), a1),
                Bounds::from_corners(point(a0.x, p0.y), point(p0.x, p1.y)),
                Bounds::from_corners(point(p1.x, p0.y), point(a1.x, p1.y)),
            ] {
                if bar.size.width > px(0.) && bar.size.height > px(0.) {
                    window.paint_quad(fill(bar, black));
                }
            }
        },
    )
}
