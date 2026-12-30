//! Plays a video with the player of macOS.

use crate::chrome::{Shades, button, text};
use gpui::{
    AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, StatefulInteractiveElement, Styled, Window, div, px,
    surface,
};
use gpui_component::slider::{Slider, SliderEvent, SliderState};
use objc2::{AnyThread, MainThreadMarker, rc::Retained, runtime::AnyObject};
use objc2_av_foundation::{AVPlayer, AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::CMTime;
use objc2_core_video::{
    CVPixelBuffer, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::{
    path::Path,
    ptr,
    time::{Duration, Instant},
};

/// How long to look for a picture after the place changed. A file may have none.
const PATIENCE: Duration = Duration::from_secs(3);
const TIMESCALE: i32 = 600;

/// The part of the player that knows nothing about windows.
pub struct Player {
    player: Retained<AVPlayer>,
    item: Retained<AVPlayerItem>,
    output: Retained<AVPlayerItemVideoOutput>,
}

impl Player {
    /// `None` outside of the main thread, or for a path that is no text.
    pub fn new(path: &Path) -> Option<Self> {
        let main = MainThreadMarker::new()?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?));
        // The only format that GPUI draws.
        let format = NSNumber::new_u32(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange);
        let is_drawable = NSNumber::new_bool(true);
        // SAFETY: the keys never change, the system lets one stand for the other type, and both
        // values have the type that their keys ask for.
        unsafe {
            let name = |key: &'static CFString| &*ptr::from_ref(key).cast::<NSString>();
            let keys = [
                name(kCVPixelBufferPixelFormatTypeKey),
                name(kCVPixelBufferMetalCompatibilityKey),
            ];
            let values: [&AnyObject; 2] = [&format, &is_drawable];
            let settings = NSDictionary::from_slices(&keys, &values);
            let output = AVPlayerItemVideoOutput::initWithPixelBufferAttributes(
                AVPlayerItemVideoOutput::alloc(),
                Some(&settings),
            );
            let item = AVPlayerItem::playerItemWithURL(&url, main);
            item.addOutput(&output);
            let player = AVPlayer::playerWithPlayerItem(Some(&item), main);
            Some(Self {
                player,
                item,
                output,
            })
        }
    }

    /// `None` until the file was read.
    fn length(&self) -> Option<f64> {
        // SAFETY: on the main thread, as this type cannot leave it.
        let length = unsafe { self.item.duration().seconds() };
        (length.is_finite() && length > 0.).then_some(length)
    }

    fn place(&self) -> f64 {
        // SAFETY: as above.
        let place = unsafe { self.player.currentTime().seconds() };
        if place.is_finite() { place.max(0.) } else { 0. }
    }

    fn has_failed(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.item.status() == AVPlayerItemStatus::Failed }
    }

    fn is_playing(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.player.rate() != 0. }
    }

    fn play(&self) {
        // From the start again if it is over.
        if self
            .length()
            .is_some_and(|length| self.place() >= length - 0.05)
        {
            self.go_to(0.);
        }
        // SAFETY: as above.
        unsafe { self.player.play() };
    }

    fn pause(&self) {
        // SAFETY: as above.
        unsafe { self.player.pause() };
    }

    fn go_to(&self, seconds: f64) {
        // SAFETY: as above, and the times are valid.
        unsafe {
            let near = CMTime::with_seconds(0.1, TIMESCALE);
            let to = CMTime::with_seconds(seconds, TIMESCALE);
            self.player
                .seekToTime_toleranceBefore_toleranceAfter(to, near, near);
        }
    }

    /// The picture to show now, if it is another one than the last time.
    fn picture(&self) -> Option<CFRetained<CVPixelBuffer>> {
        // SAFETY: as above, and nobody asks for the time through the null pointer.
        unsafe {
            let now = self.player.currentTime();
            let is_new = self.output.hasNewPixelBufferForItemTime(now);
            let output = &self.output;
            let picture = is_new.then(|| {
                output.copyPixelBufferForItemTime_itemTimeForDisplay(now, ptr::null_mut())
            });
            picture.flatten().map(Into::into)
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // Or its sound could go on for a moment.
        self.pause();
    }
}

pub struct VideoView {
    player: Player,
    picture: Option<CFRetained<CVPixelBuffer>>,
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

    fn toggle(&mut self, cx: &mut Context<Self>) {
        match self.player.is_playing() {
            true => self.player.pause(),
            false => self.player.play(),
        }
        cx.notify();
    }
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
            self.picture = Some(picture);
            self.waiting = None;
        }
        let problem = self.player.has_failed().then(|| {
            text(12.5, shades.muted, "macOS cannot play this file.")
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
                    .children(self.picture.clone().map(|one| surface(one).size_full())),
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

    #[test]
    fn times_are_short() {
        assert_eq!(clock(5.9), "0:05");
        assert_eq!(clock(65.), "1:05");
        assert_eq!(clock(3_725.), "1:02:05");
    }
}
