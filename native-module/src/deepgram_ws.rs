//! Real-time Deepgram Nova-3 WebSocket streaming STT client for the C ABI.
//!
//! Uses `tungstenite` with mature OS `native-tls` (macOS Security.framework /
//! Windows Schannel) on a dedicated background thread:
//!   - Streams 16 kHz mono linear16 PCM directly over WSS (`interim_results=true`,
//!     `endpointing=300`, `utterance_end_ms=1000`, `smart_format=true`, `language=multi`).
//!   - Sends `{"type":"KeepAlive"}` every 6 s during silence.
//!   - Emits typed events (`Interim`, `Final`, `TurnEnd`, `Status`, `Error`) into a
//!     non-blocking queue polled by Blood's UI loop via `mycue_stt_poll`.
//!   - Never logs API keys.

use std::collections::VecDeque;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use once_cell::sync::Lazy;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

const DEEPGRAM_WS_URL: &str = "wss://api.deepgram.com/v1/listen?model=nova-3&encoding=linear16&sample_rate=16000&channels=1&interim_results=true&endpointing=300&utterance_end_ms=1000&vad_events=true&smart_format=true&no_delay=true&language=multi";
const MAX_AUDIO_QUEUE_BYTES: usize = 16_000 * 2 * 4; // 4 s cap to stay real-time
const MAX_EVENTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttEvent {
    /// 1 = Interim, 2 = Final, 3 = TurnEnd (speech_final / UtteranceEnd), 4 = Status, -2 = Error
    pub kind: i32,
    pub text: String,
}

struct ActiveStt {
    stop: Arc<AtomicBool>,
    pcm_tx: Arc<Mutex<VecDeque<u8>>>,
    events: Arc<Mutex<VecDeque<SttEvent>>>,
    worker: Option<JoinHandle<()>>,
}

static ACTIVE_STT: Lazy<Mutex<Option<ActiveStt>>> = Lazy::new(|| Mutex::new(None));

fn parse_dotenv_key(content: &str, target: &str) -> Option<String> {
    let prefix = format!("{}=", target);
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix(&prefix) {
            let v = rest.trim();
            let unquoted = if v.len() >= 2
                && ((v.starts_with('"') && v.ends_with('"'))
                    || (v.starts_with('\'') && v.ends_with('\'')))
            {
                v[1..v.len() - 1].trim()
            } else {
                v
            };
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn load_deepgram_key() -> Option<String> {
    if let Ok(v) = std::env::var("DEEPGRAM_API_KEY") {
        let t = v.trim();
        if !t.is_empty() {
            return Some(t.to_string());
        }
    }
    let mut candidates = vec![".env".to_string(), "../.env".to_string()];
    #[cfg(target_os = "windows")]
    if let Ok(ad) = std::env::var("APPDATA") {
        candidates.push(format!("{}\\mycue\\.env", ad));
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                candidates.push(format!("{}/mycue/.env", xdg.trim()));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            if !home.trim().is_empty() {
                candidates.push(format!("{}/.config/mycue/.env", home.trim()));
            }
        }
    }
    for path in candidates {
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() <= 65_536 {
                if let Ok(txt) = std::fs::read_to_string(&path) {
                    if let Some(k) = parse_dotenv_key(&txt, "DEEPGRAM_API_KEY") {
                        return Some(k);
                    }
                }
            }
        }
    }
    None
}

fn push_event(events: &Arc<Mutex<VecDeque<SttEvent>>>, kind: i32, text: String) {
    if let Ok(mut q) = events.lock() {
        // Coalesce consecutive Interim events so UI always sees the freshest caption.
        if kind == 1 {
            if let Some(last) = q.back_mut() {
                if last.kind == 1 {
                    last.text = text;
                    return;
                }
            }
        }
        if q.len() >= MAX_EVENTS {
            q.pop_front();
        }
        q.push_back(SttEvent { kind, text });
    }
}

pub fn parse_deepgram_ws_message(raw: &str) -> Option<SttEvent> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let msg_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if msg_type == "UtteranceEnd" {
        return Some(SttEvent {
            kind: 3,
            text: String::new(),
        });
    }
    if msg_type == "Results" {
        let transcript = v
            .get("channel")
            .and_then(|c| c.get("alternatives"))
            .and_then(|a| a.get(0))
            .and_then(|alt| alt.get("transcript"))
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim();
        let is_final = v.get("is_final").and_then(|b| b.as_bool()).unwrap_or(false);
        let speech_final = v
            .get("speech_final")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        if transcript.is_empty() {
            if speech_final {
                return Some(SttEvent {
                    kind: 3,
                    text: String::new(),
                });
            }
            return None;
        }
        let kind = if speech_final {
            3
        } else if is_final {
            2
        } else {
            1
        };
        return Some(SttEvent {
            kind,
            text: transcript.to_string(),
        });
    }
    None
}

fn set_socket_nonblocking(ws: &mut WebSocket<MaybeTlsStream<TcpStream>>) {
    match ws.get_mut() {
        MaybeTlsStream::Plain(s) => {
            let _ = s.set_nonblocking(true);
        }
        MaybeTlsStream::NativeTls(s) => {
            let _ = s.get_mut().set_nonblocking(true);
        }
        _ => {}
    }
}

fn connect_deepgram(api_key: &str) -> Result<WebSocket<MaybeTlsStream<TcpStream>>, String> {
    let mut req = DEEPGRAM_WS_URL
        .into_client_request()
        .map_err(|e| format!("Invalid Deepgram WS URL: {}", e))?;
    let auth_val = HeaderValue::from_str(&format!("Token {}", api_key))
        .map_err(|_| "Invalid Deepgram API key header".to_string())?;
    req.headers_mut().insert("Authorization", auth_val);
    let (mut ws, _resp) =
        tungstenite::connect(req).map_err(|e| format!("Deepgram WS connect failed: {}", e))?;
    set_socket_nonblocking(&mut ws);
    Ok(ws)
}

fn is_would_block(err: &tungstenite::Error) -> bool {
    match err {
        tungstenite::Error::Io(io) => matches!(
            io.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
        ),
        _ => false,
    }
}

fn run_ws_loop(
    api_key: String,
    stop: Arc<AtomicBool>,
    pcm_tx: Arc<Mutex<VecDeque<u8>>>,
    events: Arc<Mutex<VecDeque<SttEvent>>>,
) {
    let mut backoff_ms: u64 = 500;
    while !stop.load(Ordering::Relaxed) {
        let mut ws = match connect_deepgram(&api_key) {
            Ok(sock) => {
                backoff_ms = 500;
                push_event(&events, 4, "connected".to_string());
                sock
            }
            Err(e) => {
                push_event(&events, -2, e);
                let sleep_end = Instant::now() + Duration::from_millis(backoff_ms);
                while Instant::now() < sleep_end && !stop.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(50));
                }
                backoff_ms = (backoff_ms * 2).min(8_000);
                continue;
            }
        };

        let mut last_send = Instant::now();
        let mut disconnected = false;

        while !stop.load(Ordering::Relaxed) && !disconnected {
            // 1. Drain outbound 16 kHz PCM bytes in ~100 ms chunks (3200 bytes).
            let chunk: Vec<u8> = match pcm_tx.lock() {
                Ok(mut q) => {
                    let take = q.len().min(6_400);
                    q.drain(..take).collect()
                }
                Err(_) => Vec::new(),
            };
            if !chunk.is_empty() {
                match ws.send(Message::Binary(chunk)) {
                    Ok(()) => {
                        last_send = Instant::now();
                    }
                    Err(e) if is_would_block(&e) => {}
                    Err(e) => {
                        push_event(&events, -2, format!("Deepgram WS send failed: {}", e));
                        break;
                    }
                }
            } else if last_send.elapsed() >= Duration::from_secs(6) {
                match ws.send(Message::Text("{\"type\":\"KeepAlive\"}".to_string())) {
                    Ok(()) => last_send = Instant::now(),
                    Err(e) if is_would_block(&e) => {}
                    Err(_) => {
                        break;
                    }
                }
            }

            // 2. Drain all available inbound messages without blocking.
            for _ in 0..16 {
                match ws.read() {
                    Ok(Message::Text(txt)) => {
                        if let Some(ev) = parse_deepgram_ws_message(&txt) {
                            push_event(&events, ev.kind, ev.text);
                        }
                    }
                    Ok(Message::Ping(payload)) => {
                        let _ = ws.send(Message::Pong(payload));
                    }
                    Ok(Message::Close(_)) => {
                        disconnected = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(e) if is_would_block(&e) => break,
                    Err(e) => {
                        if !stop.load(Ordering::Relaxed) {
                            push_event(&events, -2, format!("Deepgram WS read ended: {}", e));
                        }
                        disconnected = true;
                        break;
                    }
                }
            }

            thread::sleep(Duration::from_millis(20));
        }

        let _ = ws.send(Message::Text("{\"type\":\"CloseStream\"}".to_string()));
        let _ = ws.close(None);
    }
}

pub fn start_streaming() -> i32 {
    let api_key = match load_deepgram_key() {
        Some(k) => k,
        None => return -2,
    };
    stop_streaming();

    let stop = Arc::new(AtomicBool::new(false));
    let pcm_tx = Arc::new(Mutex::new(VecDeque::<u8>::with_capacity(32_000)));
    let events = Arc::new(Mutex::new(VecDeque::<SttEvent>::with_capacity(MAX_EVENTS)));

    let stop_t = stop.clone();
    let pcm_t = pcm_tx.clone();
    let ev_t = events.clone();

    let worker = match thread::Builder::new()
        .name("mycue-dg-ws".to_string())
        .spawn(move || run_ws_loop(api_key, stop_t, pcm_t, ev_t))
    {
        Ok(h) => h,
        Err(_) => return -1,
    };

    if let Ok(mut guard) = ACTIVE_STT.lock() {
        *guard = Some(ActiveStt {
            stop,
            pcm_tx,
            events,
            worker: Some(worker),
        });
        0
    } else {
        -1
    }
}

pub fn stop_streaming() -> i32 {
    let old = match ACTIVE_STT.lock() {
        Ok(mut g) => g.take(),
        Err(_) => return -1,
    };
    if let Some(mut st) = old {
        st.stop.store(true, Ordering::SeqCst);
        if let Some(w) = st.worker.take() {
            let _ = w.join();
        }
    }
    0
}

/// Feeds 16 kHz mono `i16` PCM samples into the active Deepgram WebSocket stream.
pub fn push_pcm_16k(samples: &[i16]) {
    if samples.is_empty() {
        return;
    }
    let pcm_tx = match ACTIVE_STT.lock() {
        Ok(g) => match g.as_ref() {
            Some(st) => st.pcm_tx.clone(),
            None => return,
        },
        Err(_) => return,
    };
    if let Ok(mut q) = pcm_tx.lock() {
        for &s in samples {
            let b = s.to_le_bytes();
            q.push_back(b[0]);
            q.push_back(b[1]);
        }
        if q.len() > MAX_AUDIO_QUEUE_BYTES {
            let drop_n = (q.len() - MAX_AUDIO_QUEUE_BYTES) & !1usize;
            q.drain(..drop_n);
        }
    };
}

pub fn poll_event() -> Option<SttEvent> {
    let events = match ACTIVE_STT.lock() {
        Ok(g) => match g.as_ref() {
            Some(st) => st.events.clone(),
            None => return None,
        },
        Err(_) => return None,
    };
    events.lock().ok().and_then(|mut q| q.pop_front())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_interim_final_speech_final_and_utterance_end() {
        let interim = r#"{"type":"Results","is_final":false,"speech_final":false,"channel":{"alternatives":[{"transcript":"can you walk"}]}}"#;
        assert_eq!(
            parse_deepgram_ws_message(interim),
            Some(SttEvent { kind: 1, text: "can you walk".into() })
        );

        let fin = r#"{"type":"Results","is_final":true,"speech_final":false,"channel":{"alternatives":[{"transcript":"Can you walk me through"}]}}"#;
        assert_eq!(
            parse_deepgram_ws_message(fin),
            Some(SttEvent { kind: 2, text: "Can you walk me through".into() })
        );

        let sf = r#"{"type":"Results","is_final":true,"speech_final":true,"channel":{"alternatives":[{"transcript":"your architecture?"}]}}"#;
        assert_eq!(
            parse_deepgram_ws_message(sf),
            Some(SttEvent { kind: 3, text: "your architecture?".into() })
        );

        let ue = r#"{"type":"UtteranceEnd","last_word_end":3.2}"#;
        assert_eq!(
            parse_deepgram_ws_message(ue),
            Some(SttEvent { kind: 3, text: String::new() })
        );
    }
}
