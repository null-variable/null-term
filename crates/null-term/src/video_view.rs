//! Plays a video with the player of the system.

#[cfg(not(target_os = "macos"))]
mod frame;
#[cfg_attr(target_os = "macos", path = "video_view/macos.rs")]
#[cfg_attr(windows, path = "video_view/windows.rs")]
#[cfg_attr(not(any(target_os = "macos", windows)), path = "video_view/linux.rs")]
mod player;

use crate::chrome::{Shades, button, text};
#[cfg(target_os = "macos")]
use gpui::surface;
use gpui::{
    AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
};
use gpui_component::slider::{Slider, SliderEvent, SliderState};
pub use player::Player;
use std::time::{Duration, Instant};

/// What is drawn.
#[cfg(target_os = "macos")]
type Picture = player::Picture;
#[cfg(not(target_os = "macos"))]
type Picture = std::sync::Arc<gpui::RenderImage>;

/// How long to look for a picture after the place changed. A file may have none.
const PATIENCE: Duration = Duration::from_secs(3);

pub struct VideoView {
    player: Player,
    picture: Option<Picture>,
    /// Since when a new picture is missing, although nothing plays.
    waiting: Option<Instant>,
    /// The place in the video, from 0 to 1.
    slider: Entity<SliderState>,
    focus: FocusHandle,
}

impl Focusable for VideoView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl VideoView {
    /// Shows the first picture, and plays once the user wants it.
    pub fn new(player: Player, cx: &mut Context<Self>) -> Self {
        let slider = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.001));
        cx.subscribe(&slider, |this, _, event, cx| {
            if let SliderEvent::Change(place) = event
                && let Some(length) = this.player.length()
            {
                this.player.go_to(f64::from(place.end()) * length);
                this.waiting = Some(Instant::now());
                cx.notify();
            }
        })
        .detach();
        Self {
            player,
            picture: None,
            waiting: Some(Instant::now()),
            slider,
            focus: cx.focus_handle(),
        }
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        self.player.pause();
        cx.notify();
    }

    #[cfg(target_os = "macos")]
    fn show(&mut self, picture: Picture, _: &mut Context<Self>) {
        self.picture = Some(picture);
    }

    #[cfg(not(target_os = "macos"))]
    fn show(&mut self, frame: player::Picture, cx: &mut Context<Self>) {
        let picture = image::RgbaImage::from_raw(frame.width, frame.height, frame.bytes);
        let Some(picture) = picture else { return };
        self.forget(cx);
        let picture = gpui::RenderImage::new(vec![image::Frame::new(picture)]);
        self.picture = Some(picture.into());
    }

    /// Call before the view goes away.
    pub fn forget(&mut self, _cx: &mut gpui::App) {
        let _picture = self.picture.take();
        #[cfg(not(target_os = "macos"))]
        if let Some(picture) = _picture {
            _cx.drop_image(picture, None);
        }
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        match self.player.is_playing() {
            true => self.player.pause(),
            false => self.player.play(),
        }
        cx.notify();
    }
}

#[cfg(target_os = "macos")]
fn draw(picture: Picture) -> impl IntoElement {
    surface(picture).size_full()
}

#[cfg(not(target_os = "macos"))]
fn draw(picture: Picture) -> impl IntoElement {
    use gpui::StyledImage;
    gpui::img(picture)
        .size_full()
        .object_fit(gpui::ObjectFit::Contain)
}

fn clock(seconds: f64) -> String {
    let seconds = seconds as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

impl Render for VideoView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let is_playing = self.player.is_playing();
        let length = self.player.length();
        let place = self.player.place();
        let is_waiting = self.waiting.is_some_and(|since| since.elapsed() < PATIENCE);
        if is_playing || is_waiting {
            if let Some(length) = length {
                let part = (place / length).clamp(0., 1.) as f32;
                self.slider
                    .update(cx, |slider, cx| slider.set_value(part, window, cx));
            }
            window.request_animation_frame();
        }
        if let Some(picture) = self.player.picture() {
            self.show(picture, cx);
            self.waiting = None;
        }
        let has_failed = self.player.has_failed() || self.picture.is_none() && !is_waiting;
        let problem = has_failed.then(|| {
            text(
                12.5,
                shades.muted,
                "The player of this system cannot show this file.",
            )
            .debug_selector(|| "video-problem".into())
        });
        let times = format!("{} / {}", clock(place), clock(length.unwrap_or_default()));
        let play = button(
            "video-play",
            if is_playing { "Pause" } else { "Play" },
            &shades,
        )
        .debug_selector(|| "video-play".into())
        .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)));
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "space" && !event.is_held {
                    this.toggle(cx);
                    cx.stop_propagation();
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .items_center()
                    .justify_center()
                    .children(problem)
                    .children(self.picture.clone().map(draw)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .px(px(14.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(shades.border)
                    .child(play)
                    .child(
                        div()
                            .flex_1()
                            .child(Slider::new(&self.slider).accessibility_label("Place")),
                    )
                    .child(text(11.5, shades.muted, times).flex_none()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::clock;

    /// The player of macOS only works on the main thread, which tests do not have.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_video_plays_to_its_end() {
        use super::Player;
        use std::{
            path::Path,
            thread::sleep,
            time::{Duration, Instant},
        };
        // SAFETY: the player below is gone before the thread ends.
        #[cfg(windows)]
        unsafe {
            use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
        }
        let wait = |what: &str, is_so: &mut dyn FnMut() -> bool| {
            let begin = Instant::now();
            while !is_so() {
                assert!(begin.elapsed() < Duration::from_secs(30), "{what}");
                sleep(Duration::from_millis(5));
            }
        };
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/video_view/sample.mp4");
        let player = Player::new(&file).expect("the system has a player");
        let mut picture = None;
        wait("no first picture", &mut || {
            assert!(!player.has_failed());
            picture = player.picture();
            picture.is_some()
        });
        let picture = picture.unwrap();
        assert_eq!((picture.width, picture.height), (320, 180));
        let (pixels, rest) = picture.bytes.as_chunks::<4>();
        assert_eq!((pixels.len(), rest.len()), (320 * 180, 0));
        assert!(pixels.iter().all(|pixel| pixel[3] == 255), "see-through");
        assert!(pixels.iter().any(|pixel| pixel != &pixels[0]), "empty");
        assert!((player.length().unwrap() - 2.).abs() < 0.2);
        assert!(!player.is_playing());

        player.play();
        let mut pictures = 0;
        wait("it does not end", &mut || {
            pictures += usize::from(player.picture().is_some());
            !player.is_playing()
        });
        assert!(pictures > 5, "{pictures} pictures");
        player.go_to(1.);
        wait("it does not move", &mut || {
            (player.place() - 1.).abs() < 0.2
        });
        assert!(!player.has_failed());
    }

    #[test]
    fn times_are_short() {
        assert_eq!(clock(5.9), "0:05");
        assert_eq!(clock(65.), "1:05");
        assert_eq!(clock(3_725.), "1:02:05");
    }
}
