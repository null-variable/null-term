//! The player of macOS.

use objc2::{AnyThread, MainThreadMarker, rc::Retained, runtime::AnyObject};
use objc2_av_foundation::{AVPlayer, AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput};
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::CMTime;
use objc2_core_video::{
    CVPixelBuffer, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use std::{path::Path, ptr};

pub type Picture = CFRetained<CVPixelBuffer>;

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
    pub fn length(&self) -> Option<f64> {
        // SAFETY: on the main thread, as this type cannot leave it.
        let length = unsafe { self.item.duration().seconds() };
        (length.is_finite() && length > 0.).then_some(length)
    }

    pub fn place(&self) -> f64 {
        // SAFETY: as above.
        let place = unsafe { self.player.currentTime().seconds() };
        if place.is_finite() { place.max(0.) } else { 0. }
    }

    pub fn has_failed(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.item.status() == AVPlayerItemStatus::Failed }
    }

    pub fn is_playing(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.player.rate() != 0. }
    }

    pub fn play(&self) {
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

    pub fn pause(&self) {
        // SAFETY: as above.
        unsafe { self.player.pause() };
    }

    pub fn go_to(&self, seconds: f64) {
        // SAFETY: as above, and the times are valid.
        unsafe {
            let near = CMTime::with_seconds(0.1, TIMESCALE);
            let to = CMTime::with_seconds(seconds, TIMESCALE);
            self.player
                .seekToTime_toleranceBefore_toleranceAfter(to, near, near);
        }
    }

    /// The picture to show now, if it is another one than the last time.
    pub fn picture(&self) -> Option<Picture> {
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
