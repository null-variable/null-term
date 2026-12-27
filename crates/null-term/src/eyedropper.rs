//! Takes a color from anywhere on the screen.

/// `None` when the user cancels.
#[cfg(target_os = "macos")]
pub async fn pick() -> Result<Option<u32>, String> {
    use block2::RcBlock;
    use futures::channel::oneshot;
    use objc2_app_kit::{NSColor, NSColorSampler, NSColorSpace};
    use std::cell::Cell;

    let (sender, picked) = oneshot::channel();
    let sender = Cell::new(Some(sender));
    let done = RcBlock::new(move |picked: *mut NSColor| {
        // SAFETY: null or a color that is valid during the call.
        let picked = unsafe { picked.as_ref() };
        let picked = picked.and_then(|picked| {
            let picked = picked.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
            Some(color([
                picked.redComponent(),
                picked.greenComponent(),
                picked.blueComponent(),
            ]))
        });
        if let Some(sender) = sender.take() {
            let _ = sender.send(picked);
        }
    });
    // SAFETY: the block takes what the method passes, and AppKit calls it on this main thread.
    unsafe { NSColorSampler::new().showSamplerWithSelectionHandler(&done) };
    drop(done);
    Ok(picked.await.unwrap_or_default())
}

/// `None` when the user cancels.
#[cfg(not(any(target_os = "macos", windows)))]
pub async fn pick() -> Result<Option<u32>, String> {
    use ashpd::desktop::{Color, ResponseError};

    let picked = async { Color::pick().send().await?.response() }.await;
    match picked {
        Ok(picked) => Ok(Some(color([picked.red(), picked.green(), picked.blue()]))),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(None),
        Err(error) => Err(format!(
            "The desktop does not let null-term pick a color: {error}"
        )),
    }
}

/// The color under the mouse.
#[cfg(windows)]
pub fn under_mouse() -> Option<u32> {
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{CLR_INVALID, GetDC, GetPixel, ReleaseDC},
        UI::WindowsAndMessaging::GetCursorPos,
    };

    let mut at = POINT { x: 0, y: 0 };
    // SAFETY: the pointer is to a live variable.
    if unsafe { GetCursorPos(&mut at) } == 0 {
        return None;
    }
    // SAFETY: no window means the whole screen, whose context is released below.
    let screen = unsafe { GetDC(null_mut()) };
    if screen.is_null() {
        return None;
    }
    // SAFETY: the context is live until it is released, once.
    let picked = unsafe {
        let picked = GetPixel(screen, at.x, at.y);
        ReleaseDC(null_mut(), screen);
        picked
    };
    // Windows has red in the lowest byte.
    (picked != CLR_INVALID).then(|| picked.swap_bytes() >> 8)
}

/// From red, green and blue between 0 and 1. Colors outside of sRGB get the nearest one.
#[cfg(not(windows))]
fn color(channels: [f64; 3]) -> u32 {
    let [r, g, b] = channels.map(|channel| (channel.clamp(0., 1.) * 255.).round() as u8);
    u32::from_be_bytes([0, r, g, b])
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn channels_become_a_color() {
        assert_eq!(color([1., 0.5, 0.]), 0xff8000);
        assert_eq!(color([1.2, -0.1, 0.2]), 0xff0033);
    }
}
