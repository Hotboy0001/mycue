//! Thin, zero-breaking C ABI surface for non-Node hosts (such as Blood).
//!
//! All existing N-API exports stay untouched. Every function guards against
//! unwinding panics across the FFI boundary and validates raw pointers.
//! Cross-platform: delegates directly to existing macOS/Windows implementations.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

use once_cell::sync::Lazy;
use ringbuf::traits::Consumer;
use ringbuf::HeapCons;

use crate::display_mirror::get_display_mirror_state;
use crate::front_windows::get_frontmost_app_pid;
use crate::microphone::{default_input_device_name, list_input_devices, MicrophoneStream};
use crate::speaker::list_output_devices;

const ABI_VERSION: u32 = 1;

struct ActiveMic {
    stop_tx: Option<Sender<()>>,
    owner_thread: Option<JoinHandle<()>>,
    consumer: HeapCons<f32>,
    sample_rate: u32,
}

static ACTIVE_MIC: Lazy<Mutex<Option<ActiveMic>>> = Lazy::new(|| Mutex::new(None));

/// Returns the MyCue native C ABI version.
#[no_mangle]
pub extern "C" fn mycue_native_abi_version() -> u32 {
    ABI_VERSION
}

/// Returns the number of available audio input devices, or -1 on error.
#[no_mangle]
pub extern "C" fn mycue_mic_device_count() -> i32 {
    catch_unwind(|| match list_input_devices() {
        Ok(list) => list.len().min(i32::MAX as usize) as i32,
        Err(_) => -1,
    })
    .unwrap_or(-1)
}

/// Returns the number of available audio output devices, or -1 on error.
#[no_mangle]
pub extern "C" fn mycue_output_device_count() -> i32 {
    catch_unwind(|| match list_output_devices() {
        Ok(list) => list.len().min(i32::MAX as usize) as i32,
        Err(_) => -1,
    })
    .unwrap_or(-1)
}

/// Copies the UTF-8 default microphone name into `buf` (up to `cap` bytes).
/// Returns bytes written on success, or -1 on invalid buffer / error.
///
/// # Safety
/// Caller must ensure `buf` points to at least `cap` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn mycue_mic_default_name(buf: *mut u8, cap: usize) -> i32 {
    if buf.is_null() || cap == 0 {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let name = default_input_device_name();
        let bytes = name.as_bytes();
        let len = bytes.len().min(cap).min(i32::MAX as usize);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, len);
        len as i32
    }))
    .unwrap_or(-1)
}

/// Returns the frontmost application PID, or -1 when unavailable.
#[no_mangle]
pub extern "C" fn mycue_frontmost_pid() -> i32 {
    catch_unwind(|| get_frontmost_app_pid().unwrap_or(-1)).unwrap_or(-1)
}

/// Returns 1 when any display is mirrored to another display/projector, 0 otherwise, -1 on error.
#[no_mangle]
pub extern "C" fn mycue_is_display_mirrored() -> i32 {
    catch_unwind(|| i32::from(get_display_mirror_state().mirrored)).unwrap_or(-1)
}

/// Starts capturing from the default microphone into an internal ring buffer.
/// Returns 0 on success, -1 on failure. Idempotent if already running.
#[no_mangle]
pub extern "C" fn mycue_audio_start_mic() -> i32 {
    catch_unwind(|| {
        let mut guard = match ACTIVE_MIC.lock() {
            Ok(g) => g,
            Err(_) => return -1,
        };
        if guard.is_some() {
            return 0;
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Option<(HeapCons<f32>, u32)>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let owner_thread = match thread::Builder::new()
            .name("mycue-cabi-mic".to_string())
            .spawn(move || {
                let mut mic = match MicrophoneStream::new(None) {
                    Ok(m) => m,
                    Err(_) => {
                        let _ = ready_tx.send(None);
                        return;
                    }
                };
                let consumer = match mic.take_consumer() {
                    Some(c) => c,
                    None => {
                        let _ = ready_tx.send(None);
                        return;
                    }
                };
                if mic.play().is_err() {
                    let _ = ready_tx.send(None);
                    return;
                }
                let sample_rate = mic.sample_rate();
                if ready_tx.send(Some((consumer, sample_rate))).is_err() {
                    let _ = mic.pause();
                    return;
                }
                let _ = stop_rx.recv();
                let _ = mic.pause();
            }) {
            Ok(h) => h,
            Err(_) => return -1,
        };

        match ready_rx.recv() {
            Ok(Some((consumer, sample_rate))) => {
                *guard = Some(ActiveMic {
                    stop_tx: Some(stop_tx),
                    owner_thread: Some(owner_thread),
                    consumer,
                    sample_rate,
                });
                0
            }
            _ => {
                drop(stop_tx);
                let _ = owner_thread.join();
                -1
            }
        }
    })
    .unwrap_or(-1)
}

/// Stops microphone capture and releases the audio stream.
#[no_mangle]
pub extern "C" fn mycue_audio_stop_mic() -> i32 {
    catch_unwind(|| {
        let active = match ACTIVE_MIC.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => return -1,
        };
        if let Some(mut active) = active {
            drop(active.stop_tx.take());
            if let Some(handle) = active.owner_thread.take() {
                let _ = handle.join();
            }
        }
        0
    })
    .unwrap_or(-1)
}

/// Returns the active microphone sample rate in Hz, or 0 when stopped.
#[no_mangle]
pub extern "C" fn mycue_audio_mic_sample_rate() -> u32 {
    catch_unwind(|| {
        ACTIVE_MIC
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.sample_rate))
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

/// Reads up to `max_samples` captured mono samples from the mic ring buffer as i16 PCM.
/// Returns the number of samples written, 0 when empty or stopped, or -1 on error.
///
/// # Safety
/// Caller must ensure `buf` points to at least `max_samples` writable `i16` elements.
#[no_mangle]
pub unsafe extern "C" fn mycue_audio_read_pcm_i16(buf: *mut i16, max_samples: usize) -> i32 {
    if buf.is_null() || max_samples == 0 {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let mut guard = match ACTIVE_MIC.lock() {
            Ok(g) => g,
            Err(_) => return -1,
        };
        let active = match guard.as_mut() {
            Some(a) => a,
            None => return 0,
        };
        let limit = max_samples.min(i32::MAX as usize);
        let mut written = 0usize;
        while written < limit {
            match active.consumer.try_pop() {
                Some(sample) => {
                    let clamped = sample.clamp(-1.0, 1.0);
                    let pcm = (clamped * 32767.0) as i16;
                    *buf.add(written) = pcm;
                    written += 1;
                }
                None => break,
            }
        }
        written as i32
    }))
    .unwrap_or(-1)
}

/// Writes the current global screen cursor position in top-left display coordinates
/// (logical points on macOS, physical pixels on Windows) into `out_x` / `out_y`.
/// Returns 0 on success, -1 on error / invalid pointer / unsupported platform.
///
/// # Safety
/// Caller must ensure `out_x` and `out_y` each point to a writable `f64`.
#[no_mangle]
pub unsafe extern "C" fn mycue_cursor_pos(out_x: *mut f64, out_y: *mut f64) -> i32 {
    if out_x.is_null() || out_y.is_null() {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        #[cfg(target_os = "macos")]
        {
            use core_foundation::base::{CFRelease, CFTypeRef};
            use core_graphics::event::CGEvent;
            extern "C" {
                fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
                fn CGEventGetLocation(event: *const std::ffi::c_void) -> core_graphics::geometry::CGPoint;
            }
            let _ = std::marker::PhantomData::<CGEvent>;
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return -1;
            }
            let pt = CGEventGetLocation(ev);
            CFRelease(ev as CFTypeRef);
            *out_x = pt.x;
            *out_y = pt.y;
            0
        }
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Foundation::POINT;
            use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt).is_ok() {
                *out_x = pt.x as f64;
                *out_y = pt.y as f64;
                0
            } else {
                -1
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            -1
        }
    }))
    .unwrap_or(-1)
}
