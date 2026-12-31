//! Pictures of a video in the memory of this process.

/// No side of a picture has more pixels, as each one is copied.
pub const MAX_SIDE: u32 = 1920;

pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Blue, green, red and one more for each pixel, without gaps between the lines.
    pub bytes: Vec<u8>,
}

/// The size to show a video of this size in.
#[cfg(any(test, windows))]
pub fn fit(width: u32, height: u32) -> (u32, u32) {
    let longest = width.max(height).max(1);
    let most = longest.min(MAX_SIDE);
    let side = |side: u32| (u64::from(side) * u64::from(most) / u64::from(longest)).max(1) as u32;
    (side(width), side(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_videos_get_smaller() {
        assert_eq!(fit(640, 480), (640, 480));
        assert_eq!(fit(3840, 2160), (1920, 1080));
        assert_eq!(fit(1080, 7680), (270, 1920));
        assert_eq!(fit(0, 0), (1, 1));
    }
}
