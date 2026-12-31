//! `desktop-control.exe --listen`: the microphone and an offline recogniser, as a process of its own. The microphone is
//! open only between "start" and "stop", so Windows' own microphone sign tells the truth, and no sound is ever stored or
//! sent anywhere: it is recognised in memory by the speech recogniser that comes with Windows (SAPI 5, English).
//!   in:  {"op":"config","phrases":["stop","pause",...],"dictation":true}  {"op":"start"}  {"op":"stop"}
//!        {"op":"file","path":"x.wav"} (16 kHz mono 16-bit; tests without a microphone)
//!   out: {"ev":"state","listening":true}  {"ev":"level","v":0.4}  {"ev":"speech"}
//!        {"ev":"heard","text":"stop","command":true,"confidence":0.9,"ms":40}  {"ev":"nothing"}  {"ev":"error","message":"..."}

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use windows::core::{w, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, AudioCategory_Communications, AudioClientProperties, IAudioCaptureClient, IAudioClient2, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::Media::Speech::{
    ISpObjectTokenCategory, ISpRecoContext, ISpRecoGrammar, ISpRecoResult, ISpRecognizer, ISpStream, SpInprocRecognizer, SpObjectTokenCategory, SpStream, SPCAT_RECOGNIZERS, SPEI_END_SR_STREAM,
    SPEI_FALSE_RECOGNITION, SPEI_RECOGNITION, SPEVENT, SPLO_STATIC, SPRAF_Active, SPRAF_TopLevel, SPRST_ACTIVE_ALWAYS, SPRS_ACTIVE, SPWT_LEXICAL,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

pub const RATE: usize = 16_000;
/// 20 ms
const FRAME: usize = RATE / 50;
const FORMAT: WAVEFORMATEX = WAVEFORMATEX { wFormatTag: 1, nChannels: 1, nSamplesPerSec: RATE as u32, nAvgBytesPerSec: RATE as u32 * 2, nBlockAlign: 2, wBitsPerSample: 16, cbSize: 0 };
/// SPDFID_WaveFormatEx
const WAVE_FORMAT_ID: GUID = GUID::from_u128(0xc31adbae_527f_4ff5_a230_f62bb61ff70c);

fn out(v: Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}");
    let _ = o.flush();
}

// ---------- where speech begins and ends ----------

fn rms(f: &[i16]) -> f32 {
    (f.iter().map(|&s| (s as f32) * (s as f32)).sum::<f32>() / f.len().max(1) as f32).sqrt()
}

/// Cuts a stream of 20 ms frames into utterances by loudness against a floor that follows the room.
pub struct Segmenter {
    floor: f32,
    /// what was just before the speech, so the first syllable is not lost
    before: std::collections::VecDeque<Vec<i16>>,
    speech: Vec<i16>,
    loud: usize,
    recent_loud: usize,
    quiet: usize,
    pub talking: bool,
}

const PRE_ROLL: usize = 15; // 300 ms
const HANGOVER: usize = 30; // 600 ms of silence end an utterance
const MIN_LOUD: usize = 8; // less than 160 ms of sound is a click or a key
const MAX: usize = RATE * 20;

impl Segmenter {
    pub fn new() -> Segmenter {
        Segmenter { floor: 150.0, before: Default::default(), speech: Vec::new(), loud: 0, recent_loud: 0, quiet: 0, talking: false }
    }

    pub fn push(&mut self, frame: &[i16]) -> Option<Vec<i16>> {
        let r = rms(frame);
        let loud = r > (self.floor * 3.0).max(220.0);
        // quieter: follow at once; louder: slowly, and hardly while someone speaks
        self.floor = if r < self.floor { r.max(20.0) } else { self.floor + (r - self.floor) * if self.talking { 0.0005 } else { 0.02 } };
        if !self.talking {
            self.before.push_back(frame.to_vec());
            if self.before.len() > PRE_ROLL {
                self.before.pop_front();
            }
            self.recent_loud = if loud { self.recent_loud + 1 } else { 0 };
            if self.recent_loud >= 3 {
                self.talking = true;
                self.speech = self.before.drain(..).flatten().collect();
                (self.loud, self.quiet) = (3, 0);
            }
            return None;
        }
        self.speech.extend_from_slice(frame);
        if loud {
            self.loud += 1;
            self.quiet = 0;
        } else {
            self.quiet += 1;
        }
        if self.quiet >= HANGOVER || self.speech.len() >= MAX { self.flush() } else { None }
    }

    /// The end of listening: what was being said is complete.
    pub fn flush(&mut self) -> Option<Vec<i16>> {
        let (speech, loud) = (std::mem::take(&mut self.speech), self.loud);
        *self = Segmenter { floor: self.floor, ..Segmenter::new() };
        (loud >= MIN_LOUD).then_some(speech)
    }
}

// ---------- the recogniser ----------

struct Recogniser {
    engine: ISpRecognizer,
    context: ISpRecoContext,
    _commands: Option<ISpRecoGrammar>,
    _dictation: Option<ISpRecoGrammar>,
}

/// Rule ids tell a command from dictated text.
const COMMAND_RULE: u32 = 7;

struct Heard {
    text: String,
    command: bool,
    confidence: f32,
}

impl Recogniser {
    fn new(phrases: &[String], dictation: bool) -> windows::core::Result<Recogniser> {
        unsafe {
            let engine: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)?;
            let cat: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)?;
            cat.SetId(SPCAT_RECOGNIZERS, false)?;
            // English ("409"), whatever the default recogniser is
            let list = cat.EnumTokens(w!("Language=409"), PCWSTR::null())?;
            let mut token = None;
            list.Next(1, &mut token, None)?;
            engine.SetRecognizer(token.as_ref())?;
            let context = engine.CreateRecoContext()?;
            context.SetNotifyWin32Event()?;
            let interest = [SPEI_RECOGNITION, SPEI_FALSE_RECOGNITION, SPEI_END_SR_STREAM].iter().fold((1u64 << 30) | (1u64 << 33), |a, e| a | 1u64 << e.0);
            context.SetInterest(interest, interest)?;
            let mut commands = None;
            if !phrases.is_empty() {
                let g = context.CreateGrammar(1)?;
                g.SetWordSequenceData(None, std::ptr::null()).ok();
                g.ResetGrammar(0x409)?;
                let mut state = Default::default();
                g.GetRule(w!("command"), COMMAND_RULE, (SPRAF_TopLevel.0 | SPRAF_Active.0) as u32, true, &mut state)?;
                for p in phrases {
                    g.AddWordTransition(state, Default::default(), &HSTRING::from(p.as_str()), w!(" "), SPWT_LEXICAL, 1.0, std::ptr::null())?;
                }
                g.Commit(0)?;
                g.SetRuleState(PCWSTR::null(), std::ptr::null_mut(), SPRS_ACTIVE)?;
                commands = Some(g);
            }
            let mut dict = None;
            if dictation {
                let g = context.CreateGrammar(2)?;
                g.LoadDictation(PCWSTR::null(), SPLO_STATIC)?;
                g.SetDictationState(SPRS_ACTIVE)?;
                dict = Some(g);
            }
            Ok(Recogniser { engine, context, _commands: commands, _dictation: dict })
        }
    }

    /// One utterance, start to end.
    fn hear(&self, pcm: &[i16]) -> windows::core::Result<Option<Heard>> {
        unsafe {
            // half a second of silence after it lets the recogniser finish the last word
            let mut bytes: Vec<u8> = pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
            bytes.resize(bytes.len() + RATE, 0);
            let mem = windows::Win32::UI::Shell::SHCreateMemStream(Some(&bytes)).ok_or_else(windows::core::Error::empty)?;
            let stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL)?;
            stream.SetBaseStream(&mem, &WAVE_FORMAT_ID, &FORMAT)?;
            self.engine.SetInput(&stream, true)?;
            self.engine.SetRecoState(SPRST_ACTIVE_ALWAYS)?;
            let (t0, mut best): (Instant, Option<Heard>) = (Instant::now(), None);
            'wait: while t0.elapsed() < Duration::from_secs(15) {
                let _ = self.context.WaitForNotifyEvent(200);
                loop {
                    let mut e = SPEVENT::default();
                    let mut n = 0;
                    if self.context.GetEvents(1, &mut e, &mut n).is_err() || n == 0 {
                        break;
                    }
                    let id = e._bitfield & 0xffff;
                    if (id == SPEI_RECOGNITION.0 || id == SPEI_FALSE_RECOGNITION.0) && e.lParam.0 != 0 {
                        let result: ISpRecoResult = windows::core::Interface::from_raw(e.lParam.0 as *mut _);
                        if id == SPEI_RECOGNITION.0 {
                            if let Ok(h) = read(&result) {
                                // a long utterance comes in several pieces
                                best = Some(match best.take() {
                                    Some(b) => Heard { text: format!("{} {}", b.text, h.text), command: false, confidence: b.confidence.min(h.confidence) },
                                    None => h,
                                });
                            }
                        }
                    } else if id == SPEI_END_SR_STREAM.0 {
                        break 'wait;
                    }
                }
            }
            Ok(best)
        }
    }
}

unsafe fn read(r: &ISpRecoResult) -> windows::core::Result<Heard> {
    let mut p = PWSTR::null();
    r.GetText(u32::MAX, u32::MAX, true, &mut p, None)?;
    let text = p.to_string().unwrap_or_default().trim().to_string();
    CoTaskMemFree(Some(p.0 as _));
    let phrase = r.GetPhrase()?;
    let b = &(*phrase).Base;
    let n = b.Rule.ulCountOfElements as usize;
    let conf = if n == 0 || b.pElements.is_null() { 0.0 } else { std::slice::from_raw_parts(b.pElements, n).iter().map(|e| e.SREngineConfidence).sum::<f32>() / n as f32 };
    let command = b.Rule.ulId == COMMAND_RULE;
    CoTaskMemFree(Some(phrase as _));
    Ok(Heard { text, command, confidence: conf })
}

// ---------- the microphone ----------

fn capture(on: Arc<AtomicBool>, to: Sender<Job>) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let client: IAudioClient2 = devices.GetDefaultAudioEndpoint(eCapture, eCommunications)?.Activate(CLSCTX_ALL, None)?;
        // "communications": Windows and the driver add their echo cancellation and noise suppression where they have them
        let props = AudioClientProperties { cbSize: std::mem::size_of::<AudioClientProperties>() as u32, eCategory: AudioCategory_Communications, ..Default::default() };
        let _ = client.SetClientProperties(&props);
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 1_000_000, 0, &FORMAT, None)?;
        let ready = CreateEventW(None, false, false, None)?;
        client.SetEventHandle(ready)?;
        let cap: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        out(json!({"ev": "state", "listening": true}));
        let mut seg = Segmenter::new();
        let mut buf: Vec<i16> = Vec::with_capacity(FRAME * 4);
        let (mut peak, mut told) = (0f32, Instant::now());
        while on.load(Ordering::Relaxed) {
            WaitForSingleObject(ready, 200);
            while cap.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags) = (std::ptr::null_mut(), 0, 0);
                cap.GetBuffer(&mut data, &mut n, &mut flags, None, None)?;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    buf.resize(buf.len() + n as usize, 0);
                } else {
                    buf.extend_from_slice(std::slice::from_raw_parts(data as *const i16, n as usize));
                }
                cap.ReleaseBuffer(n)?;
            }
            let whole = buf.len() / FRAME * FRAME;
            for f in buf[..whole].chunks(FRAME) {
                peak = peak.max(rms(f));
                let was = seg.talking;
                if let Some(u) = seg.push(f) {
                    let _ = to.send(Job::Utterance(u));
                }
                if seg.talking && !was {
                    out(json!({"ev": "speech"}));
                }
            }
            buf.drain(..whole);
            if told.elapsed() > Duration::from_millis(100) {
                out(json!({"ev": "level", "v": ((peak / 6000.0).sqrt().min(1.0) * 100.0).round() / 100.0}));
                (peak, told) = (0.0, Instant::now());
            }
        }
        let _ = client.Stop();
        let _ = windows::Win32::Foundation::CloseHandle(ready);
        let _ = to.send(seg.flush().map(Job::Utterance).unwrap_or(Job::Nothing));
    }
    Ok(())
}

enum Job {
    Config(Vec<String>, bool),
    Utterance(Vec<i16>),
    Nothing,
}

fn recognise(rx: Receiver<Job>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut rec = None;
    for job in rx {
        match job {
            Job::Config(phrases, dictation) => match Recogniser::new(&phrases, dictation) {
                Ok(r) => rec = Some(r),
                Err(e) => out(json!({"ev": "error", "message": format!("the offline recogniser is not available: {}", e.message())})),
            },
            Job::Nothing => out(json!({"ev": "nothing"})),
            Job::Utterance(pcm) => {
                let t = Instant::now();
                match rec.as_ref().map(|r| r.hear(&pcm)) {
                    Some(Ok(Some(h))) if !h.text.is_empty() => {
                        out(json!({"ev": "heard", "text": h.text, "command": h.command, "confidence": (h.confidence * 100.0).round() / 100.0, "ms": t.elapsed().as_millis() as u64}))
                    }
                    Some(Err(e)) => out(json!({"ev": "error", "message": e.message()})),
                    _ => out(json!({"ev": "nothing"})),
                }
            }
        }
    }
}

/// 16 kHz mono 16-bit samples of a WAV file.
fn wav(path: &str) -> Result<Vec<i16>, String> {
    let b = std::fs::read(path).map_err(|e| e.to_string())?;
    let at = b.windows(4).position(|w| w == b"data").ok_or("no data chunk")? + 8;
    Ok(b.get(at..).unwrap_or(&[]).chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect())
}

pub fn run() -> i32 {
    let (to, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || recognise(rx));
    let on: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
    let off = || {
        if let Some(f) = on.lock().unwrap().take() {
            f.store(false, Ordering::Relaxed);
        }
    };
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let m: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        match m["op"].as_str().unwrap_or("") {
            "config" => {
                let phrases = m["phrases"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
                let _ = to.send(Job::Config(phrases, m["dictation"].as_bool().unwrap_or(true)));
            }
            "start" => {
                off();
                let flag = Arc::new(AtomicBool::new(true));
                *on.lock().unwrap() = Some(flag.clone());
                let to = to.clone();
                std::thread::spawn(move || {
                    if let Err(e) = capture(flag, to) {
                        out(json!({"ev": "error", "message": format!("microphone: {}", e.message())}));
                    }
                    out(json!({"ev": "state", "listening": false}));
                });
            }
            "stop" => off(),
            "file" => match wav(m["path"].as_str().unwrap_or("")) {
                Ok(pcm) => {
                    let mut seg = Segmenter::new();
                    let mut any = false;
                    for f in pcm.chunks_exact(FRAME) {
                        if let Some(u) = seg.push(f) {
                            any = true;
                            let _ = to.send(Job::Utterance(u));
                        }
                    }
                    match seg.flush() {
                        Some(u) => drop(to.send(Job::Utterance(u))),
                        None if !any => drop(to.send(Job::Nothing)),
                        None => {}
                    }
                }
                Err(e) => out(json!({"ev": "error", "message": e})),
            },
            _ => {}
        }
    }
    off();
    drop(to);
    let _ = worker.join();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: usize, amp: f32) -> Vec<i16> {
        (0..RATE * ms / 1000).map(|i| ((i as f32 * 0.2).sin() * amp) as i16).collect()
    }

    fn cut(parts: &[(usize, f32)]) -> Vec<usize> {
        let all: Vec<i16> = parts.iter().flat_map(|&(ms, a)| tone(ms, a)).collect();
        let mut s = Segmenter::new();
        let mut got: Vec<usize> = all.chunks_exact(FRAME).filter_map(|f| s.push(f)).map(|u| u.len() * 1000 / RATE).collect();
        got.extend(s.flush().map(|u| u.len() * 1000 / RATE));
        got
    }

    #[test]
    fn two_sentences_with_the_syllable_before_each() {
        let got = cut(&[(500, 40.0), (900, 5000.0), (900, 40.0), (700, 5000.0), (900, 40.0)]);
        assert_eq!(got.len(), 2);
        assert!((1700..=1900).contains(&got[0]), "{got:?}"); // 240 before + 900 + 600 after
    }

    #[test]
    fn clicks_silence_and_a_steady_fan_are_not_speech() {
        assert!(cut(&[(3000, 40.0)]).is_empty());
        assert!(cut(&[(500, 40.0), (80, 8000.0), (900, 40.0)]).is_empty());
        assert!(cut(&[(6000, 260.0)]).is_empty(), "a fan");
    }

    #[test]
    fn speech_still_running_when_the_key_is_let_go_counts() {
        assert_eq!(cut(&[(300, 40.0), (600, 5000.0)]).len(), 1);
    }
}
