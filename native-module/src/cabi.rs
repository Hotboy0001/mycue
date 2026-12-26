//! Thin, zero-breaking C ABI surface for non-Node hosts (such as Blood).
//!
//! All existing N-API exports stay untouched. Every function guards against
//! unwinding panics across the FFI boundary and validates raw pointers.
//! Cross-platform: delegates directly to existing macOS/Windows implementations.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

use once_cell::sync::Lazy;
use ringbuf::traits::Consumer;
use ringbuf::HeapCons;

use crate::display_mirror::get_display_mirror_state;
use crate::front_windows::get_frontmost_app_pid;
use crate::microphone::{default_input_device_name, list_input_devices, MicrophoneStream};
use crate::speaker::{list_output_devices, SpeakerInput};

const ABI_VERSION: u32 = 2;

struct ActiveMic {
    stop_tx: Option<Sender<()>>,
    owner_thread: Option<JoinHandle<()>>,
    consumer: HeapCons<f32>,
    sample_rate: u32,
}

static ACTIVE_MIC: Lazy<Mutex<Option<ActiveMic>>> = Lazy::new(|| Mutex::new(None));
static ACTIVE_SYS: Lazy<Mutex<Option<ActiveMic>>> = Lazy::new(|| Mutex::new(None));
static HOTKEY_PENDING: AtomicI32 = AtomicI32::new(0);

#[cfg(target_os = "macos")]
struct MacHotkeys {
    handler_ref: usize,
    hk1: usize,
    hk2: usize,
}
#[cfg(target_os = "macos")]
static MAC_HOTKEYS: Lazy<Mutex<Option<MacHotkeys>>> = Lazy::new(|| Mutex::new(None));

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
            #[repr(C)]
            struct CabiPoint {
                x: f64,
                y: f64,
            }
            extern "C" {
                fn CGEventCreate(source: *const std::ffi::c_void) -> *mut std::ffi::c_void;
                #[link_name = "CGEventGetLocation"]
                fn cabi_cge_get_location(event: *mut std::ffi::c_void) -> CabiPoint;
            }
            let ev = CGEventCreate(std::ptr::null());
            if ev.is_null() {
                return -1;
            }
            let pt = cabi_cge_get_location(ev);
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

/// Starts capturing system output audio (Core Audio Tap / ScreenCaptureKit on macOS,
/// WASAPI loopback on Windows) into an internal ring buffer.
/// Returns 0 on success, -1 on failure. Idempotent if already running.
#[no_mangle]
pub extern "C" fn mycue_audio_start_system() -> i32 {
    catch_unwind(|| {
        let mut guard = match ACTIVE_SYS.lock() {
            Ok(g) => g,
            Err(_) => return -1,
        };
        if guard.is_some() {
            return 0;
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Option<(HeapCons<f32>, u32)>>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let owner_thread = match thread::Builder::new()
            .name("mycue-cabi-sys".to_string())
            .spawn(move || {
                let input = match SpeakerInput::new(None) {
                    Ok(i) => i,
                    Err(_) => {
                        let _ = ready_tx.send(None);
                        return;
                    }
                };
                let mut stream = match input.stream() {
                    Ok(s) => s,
                    Err(_) => {
                        let _ = ready_tx.send(None);
                        return;
                    }
                };
                let consumer = match stream.take_consumer() {
                    Some(c) => c,
                    None => {
                        let _ = ready_tx.send(None);
                        return;
                    }
                };
                let sample_rate = stream.sample_rate();
                if ready_tx.send(Some((consumer, sample_rate))).is_err() {
                    return;
                }
                let _ = stop_rx.recv();
                #[cfg(target_os = "macos")]
                stream.pause();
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

/// Stops system audio capture and releases the stream.
#[no_mangle]
pub extern "C" fn mycue_audio_stop_system() -> i32 {
    catch_unwind(|| {
        let active = match ACTIVE_SYS.lock() {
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

/// Returns the active system audio sample rate in Hz, or 0 when stopped.
#[no_mangle]
pub extern "C" fn mycue_audio_system_sample_rate() -> u32 {
    catch_unwind(|| {
        ACTIVE_SYS
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.sample_rate))
            .unwrap_or(0)
    })
    .unwrap_or(0)
}

/// Reads up to `max_samples` captured system audio samples as i16 PCM.
/// Returns samples written, 0 when empty/stopped, or -1 on error.
///
/// # Safety
/// Caller must ensure `buf` points to at least `max_samples` writable `i16` elements.
#[no_mangle]
pub unsafe extern "C" fn mycue_audio_read_system_pcm_i16(buf: *mut i16, max_samples: usize) -> i32 {
    if buf.is_null() || max_samples == 0 {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let mut guard = match ACTIVE_SYS.lock() {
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
                    *buf.add(written) = (clamped * 32767.0) as i16;
                    written += 1;
                }
                None => break,
            }
        }
        written as i32
    }))
    .unwrap_or(-1)
}

/// Registers permission-free global hotkeys on macOS via Carbon on the MAIN thread
/// (no background thread, no `ReceiveNextEvent`, no `NSTextInputContext` race):
///   - id 1: `Cmd + Shift + H` (toggle overlay visibility)
///   - id 2: `Cmd + Shift + L` (toggle listening)
/// Must be called from the main thread after `NSApplication` initialization.
/// Returns 0 on success, -1 on failure or unsupported platform.
#[no_mangle]
pub extern "C" fn mycue_hotkey_start() -> i32 {
    catch_unwind(|| {
        #[cfg(target_os = "macos")]
        {
            use std::ffi::c_void;
            use std::ptr;

            let mut guard = match MAC_HOTKEYS.lock() {
                Ok(g) => g,
                Err(_) => return -1,
            };
            if guard.is_some() {
                return 0;
            }
            HOTKEY_PENDING.store(0, Ordering::SeqCst);

            #[repr(C)]
            #[derive(Copy, Clone)]
            struct EventTypeSpec {
                event_class: u32,
                event_kind: u32,
            }
            #[repr(C)]
            #[derive(Copy, Clone)]
            struct EventHotKeyID {
                signature: u32,
                id: u32,
            }

            const K_EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
            const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
            const K_EVENT_PARAM_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
            const TYPE_EVENT_HOT_KEY_ID: u32 = u32::from_be_bytes(*b"hkid");
            const CMD_KEY: u32 = 1 << 8;
            const SHIFT_KEY: u32 = 1 << 9;
            const K_VK_ANSI_H: u32 = 4;
            const K_VK_ANSI_L: u32 = 37;
            const HOTKEY_SIG: u32 = u32::from_be_bytes(*b"MYCU");

            type EventHandlerUPP = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

            #[link(name = "Carbon", kind = "framework")]
            extern "C" {
                fn GetApplicationEventTarget() -> *mut c_void;
                fn InstallEventHandler(
                    target: *mut c_void,
                    handler: EventHandlerUPP,
                    num_types: u32,
                    list: *const EventTypeSpec,
                    user_data: *mut c_void,
                    out_ref: *mut *mut c_void,
                ) -> i32;
                fn RegisterEventHotKey(
                    key_code: u32,
                    modifiers: u32,
                    id: EventHotKeyID,
                    target: *mut c_void,
                    options: u32,
                    out_ref: *mut *mut c_void,
                ) -> i32;
                fn GetEventParameter(
                    event: *mut c_void,
                    name: u32,
                    desired_type: u32,
                    actual_type: *mut u32,
                    buffer_size: u32,
                    actual_size: *mut u32,
                    data: *mut c_void,
                ) -> i32;
            }

            unsafe extern "C" fn on_hotkey(
                _next: *mut c_void,
                event: *mut c_void,
                _user_data: *mut c_void,
            ) -> i32 {
                let mut hkid = EventHotKeyID { signature: 0, id: 0 };
                let rc = GetEventParameter(
                    event,
                    K_EVENT_PARAM_DIRECT_OBJECT,
                    TYPE_EVENT_HOT_KEY_ID,
                    ptr::null_mut(),
                    std::mem::size_of::<EventHotKeyID>() as u32,
                    ptr::null_mut(),
                    &mut hkid as *mut _ as *mut c_void,
                );
                if std::env::var_os("MYCUE_DEBUG_HOTKEY").is_some() {
                    eprintln!("[mycue-hotkey] fired rc={} sig={:#x} id={}", rc, hkid.signature, hkid.id);
                }
                if rc == 0 && hkid.signature == HOTKEY_SIG && (hkid.id == 1 || hkid.id == 2) {
                    HOTKEY_PENDING.store(hkid.id as i32, Ordering::SeqCst);
                }
                0
            }

            // Guard against calling off the main thread where HIToolbox asserts.
            #[link(name = "pthread")]
            extern "C" {
                fn pthread_main_np() -> i32;
            }
            unsafe {
                let dbg = std::env::var_os("MYCUE_DEBUG_HOTKEY").is_some();
                if pthread_main_np() != 1 {
                    if dbg { eprintln!("[mycue-hotkey] rejected: not on main thread"); }
                    return -1;
                }
                let target = GetApplicationEventTarget();
                if target.is_null() {
                    if dbg { eprintln!("[mycue-hotkey] rejected: null target"); }
                    return -1;
                }
                let spec = EventTypeSpec {
                    event_class: K_EVENT_CLASS_KEYBOARD,
                    event_kind: K_EVENT_HOT_KEY_PRESSED,
                };
                let mut handler_ref: *mut c_void = ptr::null_mut();
                let ih_rc = InstallEventHandler(target, on_hotkey, 1, &spec, ptr::null_mut(), &mut handler_ref);
                if ih_rc != 0 {
                    if dbg { eprintln!("[mycue-hotkey] InstallEventHandler failed: {}", ih_rc); }
                    return -1;
                }
                let mut hk1: *mut c_void = ptr::null_mut();
                let mut hk2: *mut c_void = ptr::null_mut();
                let r1 = RegisterEventHotKey(
                    K_VK_ANSI_H,
                    CMD_KEY | SHIFT_KEY,
                    EventHotKeyID { signature: HOTKEY_SIG, id: 1 },
                    target,
                    0,
                    &mut hk1,
                );
                let r2 = RegisterEventHotKey(
                    K_VK_ANSI_L,
                    CMD_KEY | SHIFT_KEY,
                    EventHotKeyID { signature: HOTKEY_SIG, id: 2 },
                    target,
                    0,
                    &mut hk2,
                );
                if dbg {
                    eprintln!("[mycue-hotkey] registered ih={} r1={} (hk1={}) r2={} (hk2={})", ih_rc, r1, !hk1.is_null(), r2, !hk2.is_null());
                }
                *guard = Some(MacHotkeys {
                    handler_ref: handler_ref as usize,
                    hk1: hk1 as usize,
                    hk2: hk2 as usize,
                });
                if !hk1.is_null() || !hk2.is_null() { 0 } else { -1 }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            -1
        }
    })
    .unwrap_or(-1)
}

/// Stops global hotkey listener and unregisters hotkeys.
#[no_mangle]
pub extern "C" fn mycue_hotkey_stop() -> i32 {
    catch_unwind(|| {
        #[cfg(target_os = "macos")]
        {
            use std::ffi::c_void;
            #[link(name = "Carbon", kind = "framework")]
            extern "C" {
                fn RemoveEventHandler(handler_ref: *mut c_void) -> i32;
                fn UnregisterEventHotKey(hot_key_ref: *mut c_void) -> i32;
            }
            if let Ok(mut guard) = MAC_HOTKEYS.lock() {
                if let Some(hk) = guard.take() {
                    unsafe {
                        if hk.hk1 != 0 {
                            let _ = UnregisterEventHotKey(hk.hk1 as *mut c_void);
                        }
                        if hk.hk2 != 0 {
                            let _ = UnregisterEventHotKey(hk.hk2 as *mut c_void);
                        }
                        if hk.handler_ref != 0 {
                            let _ = RemoveEventHandler(hk.handler_ref as *mut c_void);
                        }
                    }
                }
            }
        }
        HOTKEY_PENDING.store(0, Ordering::SeqCst);
        0
    })
    .unwrap_or(-1)
}

/// Consumes and returns the last pending global hotkey id (`0` = none, `1` = toggle visible, `2` = toggle listen).
#[no_mangle]
pub extern "C" fn mycue_hotkey_poll() -> i32 {
    HOTKEY_PENDING.swap(0, Ordering::SeqCst)
}
