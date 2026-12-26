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

const ABI_VERSION: u32 = 8;
const MAX_RECENT_PCM_SAMPLES: usize = 48_000 * 12;
static SYS_SPEECH_HOLD_TICKS: AtomicI32 = AtomicI32::new(0);
static MIC_STT_FALLBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn should_route_mic_to_stt(mic_fallback_enabled: bool, sys_hold_ticks: i32) -> bool {
    mic_fallback_enabled && sys_hold_ticks <= 0
}

struct RecentPcm {
    sample_rate: u32,
    samples: std::collections::VecDeque<i16>,
}

static MIC_RECENT_PCM: Lazy<Mutex<RecentPcm>> = Lazy::new(|| {
    Mutex::new(RecentPcm {
        sample_rate: 16_000,
        samples: std::collections::VecDeque::new(),
    })
});

static SYS_RECENT_PCM: Lazy<Mutex<RecentPcm>> = Lazy::new(|| {
    Mutex::new(RecentPcm {
        sample_rate: 48_000,
        samples: std::collections::VecDeque::new(),
    })
});

struct ActiveLlm {
    gen: u64,
    buf: std::sync::Arc<Mutex<std::collections::VecDeque<u8>>>,
    done: std::sync::Arc<std::sync::atomic::AtomicI32>, // 0 = running, 1 = ok, 2 = err
    kill_flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    child_pid: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

static ACTIVE_LLM: Lazy<Mutex<Option<ActiveLlm>>> = Lazy::new(|| Mutex::new(None));
static LLM_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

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
    hk3: usize,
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
                if let Ok(mut rec) = SYS_RECENT_PCM.lock() {
                    rec.sample_rate = sample_rate.max(8_000);
                    rec.samples.clear();
                }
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
        let sample_rate = active.sample_rate;
        let mut batch = Vec::new();
        while written < limit {
            match active.consumer.try_pop() {
                Some(sample) => {
                    let clamped = sample.clamp(-1.0, 1.0);
                    let pcm = (clamped * 32767.0) as i16;
                    *buf.add(written) = pcm;
                    batch.push(pcm);
                    written += 1;
                }
                None => break,
            }
        }
        if !batch.is_empty() {
            if should_route_mic_to_stt(
                MIC_STT_FALLBACK.load(Ordering::Relaxed),
                SYS_SPEECH_HOLD_TICKS.load(Ordering::Relaxed),
            ) {
                let down = resample_linear_i16(&batch, sample_rate.max(8_000), 16_000);
                crate::deepgram_ws::push_pcm_16k(&down);
            }
            if let Ok(mut rec) = MIC_RECENT_PCM.lock() {
                rec.sample_rate = sample_rate.max(8_000);
                rec.samples.extend(batch);
                if rec.samples.len() > MAX_RECENT_PCM_SAMPLES {
                    let drop_n = rec.samples.len() - MAX_RECENT_PCM_SAMPLES;
                    rec.samples.drain(..drop_n);
                }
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
                if let Ok(mut rec) = SYS_RECENT_PCM.lock() {
                    rec.sample_rate = sample_rate.max(8_000);
                    rec.samples.clear();
                }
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
        let sample_rate = active.sample_rate;
        let mut written = 0usize;
        let mut batch = Vec::with_capacity(limit.min(4096));
        while written < limit {
            match active.consumer.try_pop() {
                Some(sample) => {
                    let clamped = sample.clamp(-1.0, 1.0);
                    let pcm = (clamped * 32767.0) as i16;
                    *buf.add(written) = pcm;
                    batch.push(pcm);
                    written += 1;
                }
                None => break,
            }
        }
        if !batch.is_empty() {
            let rms = pcm_rms(&batch);
            if rms >= 60.0 {
                SYS_SPEECH_HOLD_TICKS.store(25, Ordering::Relaxed);
            } else {
                let prev = SYS_SPEECH_HOLD_TICKS.load(Ordering::Relaxed);
                if prev > 0 {
                    SYS_SPEECH_HOLD_TICKS.store(prev - 1, Ordering::Relaxed);
                }
            }
            // Always stream continuous system audio (including real silence tail so
            // Deepgram endpointing=300ms and UtteranceEnd=1000ms fire promptly).
            let down = resample_linear_i16(&batch, sample_rate.max(8_000), 16_000);
            crate::deepgram_ws::push_pcm_16k(&down);
            if let Ok(mut rec) = SYS_RECENT_PCM.lock() {
                rec.sample_rate = sample_rate.max(8_000);
                rec.samples.extend(batch);
                if rec.samples.len() > MAX_RECENT_PCM_SAMPLES {
                    let drop_n = rec.samples.len() - MAX_RECENT_PCM_SAMPLES;
                    rec.samples.drain(..drop_n);
                }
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
                if rc == 0 && hkid.signature == HOTKEY_SIG && (hkid.id == 1 || hkid.id == 2 || hkid.id == 3) {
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
                const K_VK_RETURN: u32 = 36;
                let mut hk1: *mut c_void = ptr::null_mut();
                let mut hk2: *mut c_void = ptr::null_mut();
                let mut hk3: *mut c_void = ptr::null_mut();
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
                let r3 = RegisterEventHotKey(
                    K_VK_RETURN,
                    CMD_KEY | SHIFT_KEY,
                    EventHotKeyID { signature: HOTKEY_SIG, id: 3 },
                    target,
                    0,
                    &mut hk3,
                );
                if dbg {
                    eprintln!("[mycue-hotkey] registered ih={} r1={} (hk1={}) r2={} (hk2={}) r3={} (hk3={})", ih_rc, r1, !hk1.is_null(), r2, !hk2.is_null(), r3, !hk3.is_null());
                }
                *guard = Some(MacHotkeys {
                    handler_ref: handler_ref as usize,
                    hk1: hk1 as usize,
                    hk2: hk2 as usize,
                    hk3: hk3 as usize,
                });
                if !hk1.is_null() || !hk2.is_null() || !hk3.is_null() { 0 } else { -1 }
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
                        if hk.hk3 != 0 {
                            let _ = UnregisterEventHotKey(hk.hk3 as *mut c_void);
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

unsafe fn read_c_str_opt(ptr: *const std::ffi::c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let s = std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned();
    if s.is_empty() { None } else { Some(s) }
}

fn spawn_llm_with_args(prog: String, args: Vec<String>) -> u64 {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32};
    use std::sync::Arc;

    // Cancel any previous running request cleanly.
    let _ = mycue_llm_cancel(0);

    let gen = LLM_GEN.fetch_add(1, Ordering::SeqCst);
    let buf = Arc::new(Mutex::new(std::collections::VecDeque::<u8>::new()));
    let done = Arc::new(AtomicI32::new(0));
    let kill_flag = Arc::new(AtomicBool::new(false));
    let child_pid = Arc::new(AtomicU32::new(0));

    let mut cmd = Command::new(&prog);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return 0,
    };
    child_pid.store(child.id(), Ordering::SeqCst);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let buf_t = buf.clone();
    let done_t = done.clone();
    let kill_t = kill_flag.clone();
    let pid_t = child_pid.clone();

    let _ = thread::Builder::new()
        .name("mycue-cabi-llm".to_string())
        .spawn(move || {
            let mut wrote_any = false;
            if let Some(mut out) = stdout {
                let mut tmp = [0u8; 512];
                loop {
                    if kill_t.load(Ordering::Relaxed) {
                        let _ = child.kill();
                        break;
                    }
                    match out.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            wrote_any = true;
                            if let Ok(mut q) = buf_t.lock() {
                                q.extend(&tmp[..n]);
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            let ok = if kill_t.load(Ordering::Relaxed) {
                let _ = child.kill();
                let _ = child.wait();
                false
            } else {
                child.wait().map(|st| st.success()).unwrap_or(false)
            };
            if !ok && !kill_t.load(Ordering::Relaxed) {
                if let Some(err) = stderr {
                    let mut eb = Vec::new();
                    let _ = err.take(1024).read_to_end(&mut eb);
                    if !eb.is_empty() {
                        if let Ok(mut q) = buf_t.lock() {
                            if !wrote_any {
                                q.extend(eb);
                            }
                        }
                    }
                }
            }
            pid_t.store(0, Ordering::SeqCst);
            done_t.store(if ok { 1 } else { 2 }, Ordering::SeqCst);
        });

    if let Ok(mut guard) = ACTIVE_LLM.lock() {
        *guard = Some(ActiveLlm {
            gen,
            buf,
            done,
            kill_flag,
            child_pid,
        });
        gen
    } else {
        0
    }
}

/// Spawns a local AI CLI or `mycue_llm` helper non-interactively (argv only, never a shell)
/// and streams its stdout chunks into a non-blocking queue polled via `mycue_llm_poll`.
/// Cancels any previous in-flight run. Returns generation id (> 0) on success, 0 on error.
///
/// # Safety
/// Non-null pointers must be valid NUL-terminated UTF-8 C strings.
#[no_mangle]
pub unsafe extern "C" fn mycue_llm_start(
    program: *const std::ffi::c_char,
    arg1: *const std::ffi::c_char,
    arg2: *const std::ffi::c_char,
    arg3: *const std::ffi::c_char,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let prog = match read_c_str_opt(program) {
            Some(p) => p,
            None => return 0,
        };
        let mut args = Vec::new();
        for p in [arg1, arg2, arg3] {
            if let Some(a) = read_c_str_opt(p) {
                args.push(a);
            }
        }
        spawn_llm_with_args(prog, args)
    }))
    .unwrap_or(0)
}

/// Spawns a local AI CLI or helper with arbitrary argv passed as NUL-delimited UTF-8 bytes
/// (`packed_len` bytes total, capped at 64 args / 128 KiB). Never invokes a shell.
///
/// # Safety
/// `program` must be a valid NUL-terminated C string; if `packed_len > 0`, `packed_args`
/// must be valid for reads of `packed_len` bytes.
#[no_mangle]
pub unsafe extern "C" fn mycue_llm_start_argv(
    program: *const std::ffi::c_char,
    packed_args: *const u8,
    packed_len: usize,
) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        let prog = match read_c_str_opt(program) {
            Some(p) => p,
            None => return 0,
        };
        if packed_len > 131_072 {
            return 0;
        }
        let mut args = Vec::new();
        if !packed_args.is_null() && packed_len > 0 {
            let bytes = std::slice::from_raw_parts(packed_args, packed_len);
            for part in bytes.split(|&b| b == 0) {
                if !part.is_empty() {
                    if args.len() >= 64 {
                        break;
                    }
                    args.push(String::from_utf8_lossy(part).into_owned());
                }
            }
        }
        spawn_llm_with_args(prog, args)
    }))
    .unwrap_or(0)
}

/// Polls streamed bytes from an active LLM run.
/// Returns:
///   > 0  : bytes written into `out_buf`
///     0  : still running, no new bytes yet
///    -1  : finished cleanly (EOF)
///    -2  : finished with error or cancelled
///    -3  : invalid buffer / unknown generation
///
/// # Safety
/// Caller must ensure `out_buf` points to at least `cap` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn mycue_llm_poll(gen: u64, out_buf: *mut u8, cap: usize) -> i32 {
    if out_buf.is_null() || cap == 0 {
        return -3;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let mut guard = match ACTIVE_LLM.lock() {
            Ok(g) => g,
            Err(_) => return -3,
        };
        let active = match guard.as_ref() {
            Some(a) if a.gen == gen => a,
            _ => return -3,
        };
        let mut written = 0usize;
        let limit = cap.min(i32::MAX as usize);
        if let Ok(mut q) = active.buf.lock() {
            while written < limit {
                match q.pop_front() {
                    Some(b) => {
                        *out_buf.add(written) = b;
                        written += 1;
                    }
                    None => break,
                }
            }
        }
        if written > 0 {
            return written as i32;
        }
        match active.done.load(Ordering::SeqCst) {
            1 => {
                *guard = None;
                -1
            }
            2 => {
                *guard = None;
                -2
            }
            _ => 0,
        }
    }))
    .unwrap_or(-3)
}

/// Cancels the active LLM run (if `gen == 0` or matches the active generation) and kills its child PID.
#[no_mangle]
pub extern "C" fn mycue_llm_cancel(gen: u64) -> i32 {
    catch_unwind(|| {
        let active = match ACTIVE_LLM.lock() {
            Ok(mut g) => {
                let matches = g.as_ref().map(|a| gen == 0 || a.gen == gen).unwrap_or(false);
                if matches { g.take() } else { None }
            }
            Err(_) => return -1,
        };
        if let Some(a) = active {
            a.kill_flag.store(true, Ordering::SeqCst);
            let pid = a.child_pid.load(Ordering::SeqCst);
            if pid > 0 {
                #[cfg(unix)]
                unsafe {
                    extern "C" {
                        fn kill(pid: i32, sig: i32) -> i32;
                    }
                    let _ = kill(pid as i32, 9);
                }
                #[cfg(windows)]
                {
                    let _ = std::process::Command::new("taskkill")
                        .args(["/PID", &pid.to_string(), "/F"])
                        .status();
                }
            }
        }
        0
    })
    .unwrap_or(-1)
}

fn pcm_rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum / samples.len() as f64).sqrt()
}

fn resample_linear_i16(samples: &[i16], src_rate: u32, dst_rate: u32) -> Vec<i16> {
    if samples.is_empty() || src_rate == 0 || dst_rate == 0 || src_rate == dst_rate {
        return samples.to_vec();
    }
    let out_len = ((samples.len() as u64) * (dst_rate as u64) / (src_rate as u64)).max(1) as usize;
    let mut out = Vec::with_capacity(out_len);
    if dst_rate < src_rate {
        // Simple box-filter anti-alias decimation (ideal for 48 kHz -> 16 kHz STT).
        for i in 0..out_len {
            let start = (i as u64 * src_rate as u64 / dst_rate as u64) as usize;
            let end = (((i + 1) as u64 * src_rate as u64 / dst_rate as u64) as usize)
                .max(start + 1)
                .min(samples.len());
            if start >= samples.len() {
                break;
            }
            let sum: i64 = samples[start..end].iter().map(|&s| s as i64).sum();
            out.push((sum / (end - start) as i64) as i16);
        }
    } else {
        let ratio = (src_rate as f64) / (dst_rate as f64);
        for i in 0..out_len {
            let pos = (i as f64) * ratio;
            let idx = (pos as usize).min(samples.len() - 1);
            let next = (idx + 1).min(samples.len() - 1);
            let frac = pos - idx as f64;
            let v = samples[idx] as f64 * (1.0 - frac) + samples[next] as f64 * frac;
            out.push(v.clamp(-32768.0, 32767.0) as i16);
        }
    }
    out
}

/// Chooses the cleanest speech track between system audio (`Sys`) and microphone (`Mic`),
/// preferring `Sys` when video/call audio dominates (avoids laptop mic speaker bleed),
/// and mixing both when both carry meaningful speech. Always returns 16 kHz mono PCM.
fn select_and_mix_pcm_16k(mic_rate: u32, mic: &[i16], sys_rate: u32, sys: &[i16]) -> (u32, Vec<i16>) {
    let mic_16 = resample_linear_i16(mic, mic_rate.max(8_000), 16_000);
    let sys_16 = resample_linear_i16(sys, sys_rate.max(8_000), 16_000);
    if sys_16.is_empty() {
        return (16_000, mic_16);
    }
    if mic_16.is_empty() {
        return (16_000, sys_16);
    }
    let sys_rms = pcm_rms(&sys_16);
    let mic_rms = pcm_rms(&mic_16);
    if sys_rms >= 140.0 && mic_rms < sys_rms * 0.85 {
        return (16_000, sys_16);
    }
    if sys_rms < 80.0 && mic_rms >= 80.0 {
        return (16_000, mic_16);
    }
    if sys_rms < 80.0 && mic_rms < 80.0 {
        return (16_000, Vec::new());
    }
    let len = sys_16.len().max(mic_16.len());
    let mut mixed = Vec::with_capacity(len);
    for i in 0..len {
        let s = sys_16.get(i).copied().unwrap_or(0) as f32;
        let m = mic_16.get(i).copied().unwrap_or(0) as f32;
        let v = (s * 0.65 + m * 0.65).clamp(-32768.0, 32767.0) as i16;
        mixed.push(v);
    }
    (16_000, mixed)
}

fn write_wav_mono_i16(path: &str, sample_rate: u32, samples: &[i16]) -> bool {
    let data_bytes = (samples.len() * 2) as u32;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, &wav).is_ok()
}

/// Writes the most recent `Sys`/`Mic` audio (16 kHz mono WAV, up to 12 s) to `path`.
/// When `clear != 0`, drains both turn buffers after snapshotting so auto-VAD turns never repeat.
/// Returns samples written, 0 if silent/empty, or -1 on error / invalid path.
///
/// # Safety
/// Caller must ensure `path` is a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn mycue_audio_save_turn_wav(path: *const std::ffi::c_char, clear: i32) -> i32 {
    if path.is_null() {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let out_path = match read_c_str_opt(path) {
            Some(p) => p,
            None => return -1,
        };
        let (mic_rate, mic_samples) = match MIC_RECENT_PCM.lock() {
            Ok(mut rec) => {
                let v: Vec<i16> = if clear != 0 {
                    rec.samples.drain(..).collect()
                } else {
                    rec.samples.iter().copied().collect()
                };
                (rec.sample_rate, v)
            }
            Err(_) => return -1,
        };
        let (sys_rate, sys_samples) = match SYS_RECENT_PCM.lock() {
            Ok(mut rec) => {
                let v: Vec<i16> = if clear != 0 {
                    rec.samples.drain(..).collect()
                } else {
                    rec.samples.iter().copied().collect()
                };
                (rec.sample_rate, v)
            }
            Err(_) => return -1,
        };
        let (out_rate, out_samples) = select_and_mix_pcm_16k(mic_rate, &mic_samples, sys_rate, &sys_samples);
        if out_samples.is_empty() || pcm_rms(&out_samples) < 50.0 {
            return 0;
        }
        if !write_wav_mono_i16(&out_path, out_rate, &out_samples) {
            return -1;
        }
        out_samples.len().min(i32::MAX as usize) as i32
    }))
    .unwrap_or(-1)
}

/// Writes the most recent `Sys`/`Mic` PCM audio (16 kHz mono WAV, up to 12 s) to `path`
/// without clearing the buffers (backwards-compatible wrapper over `mycue_audio_save_turn_wav`).
///
/// # Safety
/// Caller must ensure `path` is a valid NUL-terminated UTF-8 C string.
#[no_mangle]
pub unsafe extern "C" fn mycue_audio_save_recent_wav(path: *const std::ffi::c_char) -> i32 {
    mycue_audio_save_turn_wav(path, 0)
}

/// Starts real-time Deepgram Nova-3 WebSocket streaming STT (`wss://api.deepgram.com/v1/listen`).
/// Returns 0 on success, -2 if `DEEPGRAM_API_KEY` is missing, or -1 on error.
#[no_mangle]
pub extern "C" fn mycue_stt_start() -> i32 {
    catch_unwind(|| crate::deepgram_ws::start_streaming()).unwrap_or(-1)
}

/// Stops the live Deepgram WebSocket stream cleanly.
#[no_mangle]
pub extern "C" fn mycue_stt_stop() -> i32 {
    catch_unwind(|| crate::deepgram_ws::stop_streaming()).unwrap_or(-1)
}

/// Controls whether microphone PCM is allowed to fall back into Deepgram WS STT
/// when system audio is silent. Default is `0` (OFF — strict meeting mode: only
/// interviewer system audio feeds STT/Auto Answer so reading answers aloud never
/// triggers self-answers).
#[no_mangle]
pub extern "C" fn mycue_stt_set_mic_fallback(enabled: i32) -> i32 {
    MIC_STT_FALLBACK.store(enabled != 0, Ordering::SeqCst);
    0
}

/// Pushes mono `i16` PCM samples directly into the active Deepgram WebSocket stream
/// (downsampling to 16 kHz if needed). Used by tests and direct audio pipelines.
///
/// # Safety
/// `samples` must point to at least `len` readable `i16` elements.
#[no_mangle]
pub unsafe extern "C" fn mycue_stt_push_pcm_i16(
    samples: *const i16,
    len: usize,
    sample_rate: u32,
) -> i32 {
    if samples.is_null() || len == 0 {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        let slice = std::slice::from_raw_parts(samples, len.min(192_000));
        let down = resample_linear_i16(slice, sample_rate.max(8_000), 16_000);
        let n = down.len().min(i32::MAX as usize) as i32;
        crate::deepgram_ws::push_pcm_16k(&down);
        n
    }))
    .unwrap_or(-1)
}

/// Polls the next Deepgram WebSocket streaming event without blocking.
/// Writes event kind into `*out_kind` (1=Interim, 2=Final, 3=TurnEnd, 4=Connected, -2=Error, 0=None)
/// and UTF-8 text into `out_buf`. Returns bytes written (>= 0), or -1 on invalid args.
///
/// # Safety
/// Caller must provide valid writable pointers `out_kind` and `out_buf` (`cap` bytes).
#[no_mangle]
pub unsafe extern "C" fn mycue_stt_poll(
    out_kind: *mut i32,
    out_buf: *mut u8,
    cap: usize,
) -> i32 {
    if out_kind.is_null() || out_buf.is_null() || cap == 0 {
        return -1;
    }
    catch_unwind(AssertUnwindSafe(|| {
        match crate::deepgram_ws::poll_event() {
            Some(ev) => {
                *out_kind = ev.kind;
                let bytes = ev.text.as_bytes();
                let n = bytes.len().min(cap).min(i32::MAX as usize);
                if n > 0 {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf, n);
                }
                n as i32
            }
            None => {
                *out_kind = 0;
                0
            }
        }
    }))
    .unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_system_audio_when_video_dominates_mic_bleed() {
        let sys = vec![1200i16; 4800];
        let mic = vec![150i16; 4800];
        let (sr, out) = select_and_mix_pcm_16k(48_000, &mic, 48_000, &sys);
        assert_eq!(sr, 16_000);
        assert_eq!(out.len(), 1600);
        assert!(pcm_rms(&out) > 1100.0);
    }

    #[test]
    fn prefers_mic_when_system_is_silent() {
        let sys = vec![10i16; 4800];
        let mic = vec![1500i16; 4800];
        let (sr, out) = select_and_mix_pcm_16k(48_000, &mic, 48_000, &sys);
        assert_eq!(sr, 16_000);
        assert_eq!(out.len(), 1600);
        assert!(pcm_rms(&out) > 1400.0);
    }

    #[test]
    fn mixes_both_channels_without_overflow() {
        let sys = vec![28_000i16; 1600];
        let mic = vec![28_000i16; 1600];
        let (sr, out) = select_and_mix_pcm_16k(16_000, &mic, 16_000, &sys);
        assert_eq!(sr, 16_000);
        assert_eq!(out.len(), 1600);
        assert_eq!(out[0], 32_767);
    }

    #[test]
    fn skips_pure_silence() {
        let sys = vec![5i16; 1600];
        let mic = vec![5i16; 1600];
        let (_, out) = select_and_mix_pcm_16k(16_000, &mic, 16_000, &sys);
        assert!(out.is_empty());
    }

    #[test]
    fn default_meeting_mode_never_routes_mic_to_stt() {
        assert!(!should_route_mic_to_stt(false, 0));
        assert!(!should_route_mic_to_stt(false, 10));
        assert!(should_route_mic_to_stt(true, 0));
        assert!(!should_route_mic_to_stt(true, 5));
    }
}
