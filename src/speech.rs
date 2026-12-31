//! `desktop-control.exe --speak`: speech with the voices Windows already has (SAPI 5), as a small process of its own so
//! that the engine never waits for audio. One JSON object per line:
//!   in:  {"op":"config","voice":"zira","rate":1.1,"volume":90}  {"op":"say","id":1,"text":"..."}  {"op":"stop"}  {"op":"voices"}
//!   out: {"ev":"start","id":1,"ms":80}  {"ev":"end","id":1,"cancelled":false}  {"ev":"voices","names":[...]}

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Media::Speech::{ISpObjectToken, ISpObjectTokenCategory, ISpVoice, SpObjectTokenCategory, SpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPVOICESTATUS};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

const DONE: u32 = 1; // SPRS_DONE
const SPEAKING: u32 = 2; // SPRS_IS_SPEAKING

fn out(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

fn voices() -> Vec<(String, ISpObjectToken)> {
    let mut list = Vec::new();
    unsafe {
        let Ok(cat) = CoCreateInstance::<_, ISpObjectTokenCategory>(&SpObjectTokenCategory, None, CLSCTX_ALL) else { return list };
        if cat.SetId(w!("HKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Speech\\Voices"), false).is_err() {
            return list;
        }
        let Ok(e) = cat.EnumTokens(PCWSTR::null(), PCWSTR::null()) else { return list };
        loop {
            let mut t = None;
            if e.Next(1, &mut t, None).is_err() {
                break;
            }
            let Some(t) = t else { break };
            if let Ok(name) = t.GetStringValue(PCWSTR::null()) {
                list.push((name.to_string().unwrap_or_default(), t));
                CoTaskMemFree(Some(name.0 as _));
            }
        }
    }
    list
}

/// SAPI's -10..10 scale, where 10 is about three times the normal speed.
pub fn sapi_rate(rate: f64) -> i32 {
    ((rate.clamp(0.3, 3.0).ln() / 3f64.ln()) * 10.0).round() as i32
}

struct Now {
    id: Value,
    asked: Instant,
    started: bool,
}

pub fn run() -> i32 {
    let voice: ISpVoice = match unsafe { CoCreateInstance(&SpVoice, None, CLSCTX_ALL) } {
        Ok(v) => v,
        Err(e) => {
            out(json!({"ev": "error", "message": e.message()}));
            return 1;
        }
    };
    let (tx, rx) = mpsc::channel::<Value>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(v) = serde_json::from_str(&line) {
                if tx.send(v).is_err() {
                    break;
                }
            }
        }
    });
    let mut now: Option<Now> = None;
    loop {
        // asleep while nothing is said; a look every 15 ms while something is
        let msg = if now.is_some() { rx.recv_timeout(Duration::from_millis(15)) } else { rx.recv().map_err(|_| RecvTimeoutError::Disconnected) };
        match msg {
            Ok(m) => match m["op"].as_str().unwrap_or("") {
                "say" => {
                    let text = HSTRING::from(m["text"].as_str().unwrap_or("").chars().take(1000).collect::<String>());
                    // the caller sends one sentence at a time; a new one replaces what is still being said
                    if let Some(n) = now.take() {
                        out(json!({"ev": "end", "id": n.id, "cancelled": true}));
                    }
                    let r = unsafe { voice.Speak(&text, (SPF_ASYNC.0 | SPF_IS_NOT_XML.0 | SPF_PURGEBEFORESPEAK.0) as u32, None) };
                    match r {
                        Ok(()) => now = Some(Now { id: m["id"].clone(), asked: Instant::now(), started: false }),
                        Err(e) => {
                            // no audio device, most likely
                            out(json!({"ev": "error", "id": m["id"], "message": e.message()}));
                            out(json!({"ev": "end", "id": m["id"], "cancelled": true}));
                        }
                    }
                }
                "stop" => {
                    let _ = unsafe { voice.Speak(PCWSTR::null(), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None) };
                    if let Some(n) = now.take() {
                        out(json!({"ev": "end", "id": n.id, "cancelled": true}));
                    }
                }
                "config" => unsafe {
                    if let Some(r) = m["rate"].as_f64() {
                        let _ = voice.SetRate(sapi_rate(r));
                    }
                    if let Some(v) = m["volume"].as_u64() {
                        let _ = voice.SetVolume(v.min(100) as u16);
                    }
                    if let Some(want) = m["voice"].as_str().map(str::to_lowercase).filter(|w| !w.is_empty()) {
                        if let Some((_, t)) = voices().into_iter().find(|(n, _)| n.to_lowercase().contains(&want)) {
                            let _ = voice.SetVoice(&t);
                        }
                    }
                },
                "voices" => out(json!({"ev": "voices", "names": voices().into_iter().map(|(n, _)| n).collect::<Vec<_>>()})),
                _ => {}
            },
            Err(RecvTimeoutError::Disconnected) => {
                let _ = unsafe { voice.Speak(PCWSTR::null(), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None) };
                return 0;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if let Some(n) = now.as_mut() {
            let mut st = SPVOICESTATUS::default();
            if unsafe { voice.GetStatus(&mut st, std::ptr::null_mut()) }.is_err() {
                continue;
            }
            if !n.started && st.ulInputWordLen > 0 {
                n.started = true;
                out(json!({"ev": "start", "id": n.id, "ms": n.asked.elapsed().as_millis() as u64}));
            }
            if st.dwRunningState & DONE != 0 || n.started && st.dwRunningState & SPEAKING == 0 {
                out(json!({"ev": "end", "id": n.id, "cancelled": false}));
                now = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn speed_maps_to_the_sapi_scale() {
        assert_eq!(super::sapi_rate(1.0), 0);
        assert_eq!(super::sapi_rate(3.0), 10);
        assert_eq!(super::sapi_rate(9.0), 10);
        assert!(super::sapi_rate(0.8) < 0);
    }
}
