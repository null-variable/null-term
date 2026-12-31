//! The player of Linux desktops, GStreamer. It is opened at run time, as not every system has it.

use super::frame::{Frame, MAX_SIDE};
use libloading::Library;
use std::{
    cell::Cell,
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr,
};

pub type Picture = Frame;

type Object = *mut c_void;

const STATE_NULL: c_int = 1;
const STATE_PAUSED: c_int = 3;
const STATE_PLAYING: c_int = 4;
const FORMAT_TIME: c_int = 3;
const SEEK_FLUSH_ACCURATE: c_int = 1 | 2;
const MESSAGE_ERROR: c_int = 2;
const SECOND: f64 = 1e9;

macro_rules! functions {
    ($($library:literal { $($name:ident: fn($($arg:ty),* $(; $dots:tt)?) $(-> $result:ty)?;)* })*) => {
        /// What is used of the libraries, which stay open as long as this.
        struct Functions {
            $($($name: unsafe extern "C" fn($($arg),* $(, $dots)?) $(-> $result)?,)*)*
            _libraries: Vec<Library>,
        }

        impl Functions {
            fn load() -> Result<Self, libloading::Error> {
                let mut libraries = Vec::new();
                // SAFETY: these are the functions that the libraries have under these names, in
                // every version with this number.
                unsafe {
                    $(
                        let library = Library::new($library)?;
                        $(let $name = *library.get(concat!(stringify!($name), "\0").as_bytes())?;)*
                        libraries.push(library);
                    )*
                    Ok(Self { $($($name,)*)* _libraries: libraries })
                }
            }
        }
    };
}

functions! {
    "libglib-2.0.so.0" {
        g_free: fn(*mut c_void);
    }
    "libgobject-2.0.so.0" {
        g_object_set: fn(Object, *const c_char; ...);
    }
    "libgstreamer-1.0.so.0" {
        gst_init_check: fn(*mut c_int, *mut c_void, *mut c_void) -> c_int;
        gst_element_factory_make: fn(*const c_char, *const c_char) -> Object;
        gst_parse_bin_from_description: fn(*const c_char, c_int, *mut c_void) -> Object;
        gst_bin_get_by_name: fn(Object, *const c_char) -> Object;
        gst_object_ref_sink: fn(Object) -> Object;
        gst_object_unref: fn(Object);
        gst_filename_to_uri: fn(*const c_char, *mut c_void) -> *mut c_char;
        gst_element_set_state: fn(Object, c_int) -> c_int;
        gst_element_query_position: fn(Object, c_int, *mut i64) -> c_int;
        gst_element_query_duration: fn(Object, c_int, *mut i64) -> c_int;
        gst_element_seek_simple: fn(Object, c_int, c_int, i64) -> c_int;
        gst_element_get_bus: fn(Object) -> Object;
        gst_bus_pop_filtered: fn(Object, c_int) -> Object;
        gst_mini_object_unref: fn(Object);
        gst_sample_get_buffer: fn(Object) -> Object;
        gst_sample_get_caps: fn(Object) -> Object;
        gst_caps_get_structure: fn(Object, c_uint) -> Object;
        gst_structure_get_int: fn(Object, *const c_char, *mut c_int) -> c_int;
        gst_buffer_extract: fn(Object, usize, *mut c_void, usize) -> usize;
    }
    "libgstapp-1.0.so.0" {
        gst_app_sink_try_pull_preroll: fn(Object, u64) -> Object;
        gst_app_sink_try_pull_sample: fn(Object, u64) -> Object;
        gst_app_sink_is_eos: fn(Object) -> c_int;
    }
}

pub struct Player {
    gst: Functions,
    player: Object,
    /// Where the pictures arrive.
    sink: Object,
    bus: Object,
    wants_to_play: Cell<bool>,
    has_failed: Cell<bool>,
}

impl Player {
    /// `None` without GStreamer or its basic plugins.
    // shortcut: the first video on a computer waits here while GStreamer looks at its plugins.
    pub fn new(path: &Path) -> Option<Self> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let pictures = format!(
            "videoconvert ! videoscale ! appsink name=pictures max-buffers=1 drop=true \
             caps=video/x-raw,format=BGRA,pixel-aspect-ratio=1/1,\
             width=(int)[1,{MAX_SIDE}],height=(int)[1,{MAX_SIDE}]"
        );
        let pictures = CString::new(pictures).ok()?;
        let gst = Functions::load().ok()?;
        // SAFETY: the arguments have the types that the functions ask for, every object is checked
        // before it is used, and `Player` gives back what it holds.
        unsafe {
            if (gst.gst_init_check)(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) == 0 {
                return None;
            }
            let player = (gst.gst_element_factory_make)(c"playbin".as_ptr(), ptr::null());
            if player.is_null() {
                return None;
            }
            let player = (gst.gst_object_ref_sink)(player);
            let output =
                (gst.gst_parse_bin_from_description)(pictures.as_ptr(), 1, ptr::null_mut());
            let uri = (gst.gst_filename_to_uri)(path.as_ptr(), ptr::null_mut());
            if output.is_null() || uri.is_null() {
                if !output.is_null() {
                    (gst.gst_object_unref)(output);
                }
                (gst.g_free)(uri.cast());
                (gst.gst_object_unref)(player);
                return None;
            }
            let sink = (gst.gst_bin_get_by_name)(output, c"pictures".as_ptr());
            let end = ptr::null::<c_char>();
            (gst.g_object_set)(player, c"video-sink".as_ptr(), output, end);
            (gst.g_object_set)(player, c"uri".as_ptr(), uri, end);
            (gst.g_free)(uri.cast());
            let bus = (gst.gst_element_get_bus)(player);
            (gst.gst_element_set_state)(player, STATE_PAUSED);
            Some(Self {
                gst,
                player,
                sink,
                bus,
                wants_to_play: Cell::new(false),
                has_failed: Cell::new(false),
            })
        }
    }

    /// `None` until the file was read.
    pub fn length(&self) -> Option<f64> {
        let mut length = 0;
        // SAFETY: the player lives as long as this.
        let is_known = unsafe {
            (self.gst.gst_element_query_duration)(self.player, FORMAT_TIME, &mut length) != 0
        };
        (is_known && length > 0).then_some(length as f64 / SECOND)
    }

    pub fn place(&self) -> f64 {
        let mut place = 0;
        // SAFETY: as above.
        unsafe { (self.gst.gst_element_query_position)(self.player, FORMAT_TIME, &mut place) };
        place.max(0) as f64 / SECOND
    }

    pub fn has_failed(&self) -> bool {
        // SAFETY: as above, and the message belongs to the caller.
        unsafe {
            let message = (self.gst.gst_bus_pop_filtered)(self.bus, MESSAGE_ERROR);
            if !message.is_null() {
                (self.gst.gst_mini_object_unref)(message);
                self.has_failed.set(true);
            }
        }
        self.has_failed.get()
    }

    fn is_over(&self) -> bool {
        // SAFETY: as above.
        unsafe { (self.gst.gst_app_sink_is_eos)(self.sink) != 0 }
    }

    pub fn is_playing(&self) -> bool {
        self.wants_to_play.get() && !self.has_failed.get() && !self.is_over()
    }

    /// From the start again if it is over.
    pub fn play(&self) {
        if self.is_over() {
            self.go_to(0.);
        }
        self.wants_to_play.set(true);
        // SAFETY: as above.
        unsafe { (self.gst.gst_element_set_state)(self.player, STATE_PLAYING) };
    }

    pub fn pause(&self) {
        self.wants_to_play.set(false);
        // SAFETY: as above.
        unsafe { (self.gst.gst_element_set_state)(self.player, STATE_PAUSED) };
    }

    pub fn go_to(&self, seconds: f64) {
        let place = (seconds.max(0.) * SECOND) as i64;
        // SAFETY: as above.
        unsafe {
            (self.gst.gst_element_seek_simple)(self.player, FORMAT_TIME, SEEK_FLUSH_ACCURATE, place)
        };
    }

    /// The picture to show now, if it is another one than the last time.
    pub fn picture(&self) -> Option<Picture> {
        // SAFETY: as above, the sample belongs to the caller, and what it holds lives as long.
        unsafe {
            // The one for while it does not play comes first, as asking for the others drops it.
            let mut sample = (self.gst.gst_app_sink_try_pull_preroll)(self.sink, 0);
            if sample.is_null() {
                sample = (self.gst.gst_app_sink_try_pull_sample)(self.sink, 0);
            }
            if sample.is_null() {
                return None;
            }
            let frame = self.copy(sample);
            (self.gst.gst_mini_object_unref)(sample);
            frame
        }
    }

    /// # Safety
    /// `sample` must be one of the sink.
    unsafe fn copy(&self, sample: Object) -> Option<Frame> {
        // SAFETY: the caller has the sample, and the bytes have room for what is copied.
        unsafe {
            let caps = (self.gst.gst_sample_get_caps)(sample);
            let buffer = (self.gst.gst_sample_get_buffer)(sample);
            if caps.is_null() || buffer.is_null() {
                return None;
            }
            let about = (self.gst.gst_caps_get_structure)(caps, 0);
            let side = |name: &CStr| {
                let mut side = 0;
                (self.gst.gst_structure_get_int)(about, name.as_ptr(), &mut side);
                u32::try_from(side)
                    .ok()
                    .filter(|side| (1..=MAX_SIDE).contains(side))
            };
            let (width, height) = (side(c"width")?, side(c"height")?);
            let mut bytes = vec![0_u8; width as usize * height as usize * 4];
            let copied =
                (self.gst.gst_buffer_extract)(buffer, 0, bytes.as_mut_ptr().cast(), bytes.len());
            (copied == bytes.len()).then_some(Frame {
                width,
                height,
                bytes,
            })
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: nothing uses them afterwards.
        unsafe {
            (self.gst.gst_element_set_state)(self.player, STATE_NULL);
            for object in [self.sink, self.bus, self.player] {
                (self.gst.gst_object_unref)(object);
            }
        }
    }
}
