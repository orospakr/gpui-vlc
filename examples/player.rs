//! A small media player: `cargo run --example player -- <file>`.
//!
//! Space pauses, left/right seek 5 s, click the bar to seek, q quits.
//! `GPUI_VLC_ARGS="--verbose=2"` passes extra options to libVLC.

use std::{cell::Cell, path::PathBuf, rc::Rc, time::Duration};

use gpui::{
    App, Application, Bounds, Context, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    Pixels, Window, WindowBackgroundAppearance, WindowBounds, WindowOptions, canvas, div,
    prelude::*, px, relative, rgb, rgba, size,
};
use gpui_vlc::Player;

struct PlayerView {
    player: Rc<Player>,
    focus: FocusHandle,
    seek_bar: Rc<Cell<Bounds<Pixels>>>,
    title: String,
}

impl PlayerView {
    fn seek_relative(&self, seconds: i64) {
        let to = self.player.time().as_secs() as i64 + seconds;
        self.player.seek(Duration::from_secs(to.max(0) as u64));
    }
}

fn clock(time: Duration) -> String {
    let s = time.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

impl Render for PlayerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let time = self.player.time();
        let length = self.player.duration();
        let progress = if length.is_zero() { 0. } else { time.div_duration_f32(length) };
        let playing = self.player.is_playing();

        // Not a GPUI texture: this positions VLC's surface under the window.
        let video = gpui_vlc::video(&self.player).absolute().size_full();

        let seek_bar = self.seek_bar.clone();
        let seek_bounds = canvas(move |bounds, _, _| seek_bar.set(bounds), |_, _, _, _| {})
            .absolute()
            .size_full();

        div()
            .size_full()
            .flex()
            .flex_col()
            .text_color(rgb(0xe8e8e8))
            .text_sm()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                match ev.keystroke.key.as_str() {
                    "space" => this.player.toggle_pause(),
                    "left" => this.seek_relative(-5),
                    "right" => this.seek_relative(5),
                    "q" | "escape" => cx.quit(),
                    _ => return,
                }
                cx.notify();
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .child(video)
                    // Ordinary GPUI content composited over the video.
                    .child(
                        div()
                            .absolute()
                            .top_3()
                            .left_3()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgba(0x000000a0))
                            .child(self.title.clone()),
                    ),
            )
            .child(
                div()
                    .h(px(52.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_4()
                    .bg(rgb(0x1c1c1e))
                    .child(
                        div()
                            .id("play-pause")
                            .w(px(64.))
                            .py_1()
                            .flex()
                            .justify_center()
                            .rounded_md()
                            .bg(rgb(0x3a3a3c))
                            .hover(|s| s.bg(rgb(0x4a4a4c)))
                            .cursor_pointer()
                            .child(if playing { "Pause" } else { "Play" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.player.toggle_pause();
                                cx.notify();
                            })),
                    )
                    .child(clock(time))
                    .child(
                        div()
                            .id("seek")
                            .relative()
                            .flex_1()
                            .h(px(20.))
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .child(seek_bounds)
                            .child(
                                div().w_full().h(px(4.)).rounded_full().bg(rgb(0x48484a)).child(
                                    div()
                                        .h_full()
                                        .w(relative(progress.clamp(0., 1.)))
                                        .rounded_full()
                                        .bg(rgb(0xff8800)),
                                ),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    let bar = this.seek_bar.get();
                                    let frac = (ev.position.x - bar.origin.x) / bar.size.width;
                                    let length = this.player.duration();
                                    this.player.seek(length.mul_f32(frac.clamp(0., 1.)));
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(clock(length)),
            )
    }
}

fn main() {
    let Some(path) = std::env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: player <media file>");
        std::process::exit(2);
    };
    let path = std::fs::canonicalize(&path).unwrap_or(path);

    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.), px(772.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // Required: the video is composited from below the window.
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("gpui-vlc".into()),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            let args = std::env::var("GPUI_VLC_ARGS").unwrap_or_default();
            let args: Vec<&str> = args.split_whitespace().collect();
            let player = Player::with_args(window, cx, &args)
                .and_then(|player| player.open(&path).map(|()| player));
            let player = match player {
                Ok(player) => Rc::new(player),
                Err(err) => {
                    eprintln!("player: {err}");
                    std::process::exit(1);
                }
            };
            player.play();

            cx.new(|cx| {
                let focus = cx.focus_handle();
                focus.focus(window);

                // Keep the transport UI current. Video frames never go
                // through here; this only repaints the clock and seek bar.
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_millis(250)).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                })
                .detach();

                PlayerView {
                    player,
                    focus,
                    seek_bar: Rc::default(),
                    title: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                }
            })
        })
        .unwrap();
        cx.on_window_closed(|cx| cx.quit()).detach();
        cx.activate(true);
    });
}
