//! The player of Windows, Media Foundation.

use super::frame::{Frame, fit};
use std::path::Path;
use windows::{
    Win32::{
        Foundation::{RECT, S_OK},
        Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmap, IWICImagingFactory,
            WICBitmapCacheOnDemand,
        },
        Media::MediaFoundation::{
            CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory,
            IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MF_MEDIA_ENGINE_CALLBACK,
            MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_VERSION, MFCreateAttributes, MFSTARTUP_FULL,
            MFShutdown, MFStartup,
        },
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    },
    core::{BSTR, Interface, Result, implement},
};

/// `DXGI_FORMAT_B8G8R8A8_UNORM`
const BLUE_FIRST: u32 = 87;

pub type Picture = Frame;

/// The player insists on one, but is only asked.
#[implement(IMFMediaEngineNotify)]
struct Ignore;

impl IMFMediaEngineNotify_Impl for Ignore_Impl {
    fn EventNotify(&self, _: u32, _: usize, _: u32) -> Result<()> {
        Ok(())
    }
}

/// Media Foundation, as long as it is needed.
struct Library;

impl Library {
    fn start() -> Result<Self> {
        // SAFETY: each start has its end.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }?;
        Ok(Self)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: it was started.
        let _ = unsafe { MFShutdown() };
    }
}

pub struct Player {
    engine: IMFMediaEngine,
    imaging: IWICImagingFactory,
    // Dropped last.
    _library: Library,
}

impl Player {
    /// `None` on a Windows without its media features.
    pub fn new(path: &Path) -> Option<Self> {
        Self::open(path).ok()
    }

    fn open(path: &Path) -> Result<Self> {
        let library = Library::start()?;
        // SAFETY: COM runs on the main thread, and everything passed on lives long enough.
        unsafe {
            let mut settings = None;
            MFCreateAttributes(&mut settings, 2)?;
            let settings = settings.ok_or_else(windows::core::Error::empty)?;
            let notify: IMFMediaEngineNotify = Ignore.into();
            settings.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            settings.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, BLUE_FIRST)?;
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let player = Self {
                engine: factory.CreateInstance(0, &settings)?,
                imaging: CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?,
                _library: library,
            };
            player.engine.SetSource(&BSTR::from_wide(&wide(path)))?;
            Ok(player)
        }
    }

    /// `None` until the file was read.
    pub fn length(&self) -> Option<f64> {
        // SAFETY: the player lives as long as this.
        let length = unsafe { self.engine.GetDuration() };
        (length.is_finite() && length > 0.).then_some(length)
    }

    pub fn place(&self) -> f64 {
        // SAFETY: as above.
        let place = unsafe { self.engine.GetCurrentTime() };
        if place.is_finite() { place.max(0.) } else { 0. }
    }

    pub fn has_failed(&self) -> bool {
        // SAFETY: as above.
        unsafe { self.engine.GetError() }.is_ok()
    }

    pub fn is_playing(&self) -> bool {
        // SAFETY: as above.
        unsafe { !self.engine.IsPaused().as_bool() && !self.engine.IsEnded().as_bool() }
    }

    /// From the start again if it is over.
    pub fn play(&self) {
        // SAFETY: as above. If it fails, the player tells so when asked.
        let _ = unsafe { self.engine.Play() };
    }

    pub fn pause(&self) {
        // SAFETY: as above.
        let _ = unsafe { self.engine.Pause() };
    }

    pub fn go_to(&self, seconds: f64) {
        // SAFETY: as above.
        let _ = unsafe { self.engine.SetCurrentTime(seconds) };
    }

    /// The picture to show now, if it is another one than the last time.
    pub fn picture(&self) -> Option<Picture> {
        let mut time = 0;
        // SAFETY: as above. The method of the crate does not tell `S_FALSE`, no new picture, from
        // `S_OK`.
        let tick =
            unsafe { (self.engine.vtable().OnVideoStreamTick)(self.engine.as_raw(), &mut time) };
        if tick != S_OK {
            return None;
        }
        self.copy().ok()
    }

    fn copy(&self) -> Result<Frame> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: as above, and the bytes have room for every line.
        unsafe {
            self.engine
                .GetNativeVideoSize(Some(&mut width), Some(&mut height))?;
            let (width, height) = fit(width, height);
            let bitmap: IWICBitmap = self.imaging.CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapCacheOnDemand,
            )?;
            let area = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            self.engine.TransferVideoFrame(&bitmap, None, &area, None)?;
            let mut bytes = vec![0; width as usize * height as usize * 4];
            bitmap.CopyPixels(std::ptr::null(), width * 4, &mut bytes)?;
            Ok(Frame {
                width,
                height,
                bytes,
            })
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: nothing uses it afterwards.
        let _ = unsafe { self.engine.Shutdown() };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().collect()
}
