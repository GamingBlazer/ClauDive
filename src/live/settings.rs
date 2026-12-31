//! Local, versioned settings of the live assistant. No secrets here: keys belong in Windows' own protected storage.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

const VERSION: u64 = 1;

/// Every key there is, with its default.
pub fn defaults() -> &'static Value {
    static D: OnceLock<Value> = OnceLock::new();
    D.get_or_init(|| {
        json!({
            "version": VERSION,
            // auto: speech and microphone come on with a task, once allowed below; manual: only when switched on; silent: never
            "activation": "auto",
            // nothing speaks or listens before the user said so
            "consent": {"narration": false, "microphone": false, "cloudSpeech": false},
            "model": "claude-sonnet-5-6",
            "effort": "low",
            // stop rather than go past the plan's included use
            "allowOverage": false,
            // verbosity: quiet (results and questions) | normal | detailed
            "narration": {"verbosity": "normal", "voice": "", "rate": 1, "volume": 100},
            // after a task: how long the assistant stays for another sentence
            "followUpSeconds": 20,
            // how long a spoken question waits for an answer before it goes back to the terminal
            "answerSeconds": 45,
            "keepWarmMinutes": 10,
            // a new task starts a fresh conversation above this
            "maxContextTokens": 80000,
            // longest silence inside a live task before the desktop is given back
            "idleSeconds": 600,
            "pushToTalk": "RightCtrl",
            // auto | lite | balanced: how much of the PC the assistant may take
            "profile": "auto",
            // experimental: listen during the whole task without the key (echo cancellation is not proven yet)
            "handsFree": false,
            "pointer": {"mode": "animated", "color": "", "size": 44, "opacity": 1, "label": true, "highlight": true},
        })
    })
}

/// Known keys of the right type win over the defaults; everything else is ignored.
pub fn merge(base: &Value, over: &Value) -> Value {
    let Value::Object(base) = base else { return base.clone() };
    let mut out = Map::new();
    for (k, v) in base {
        let o = &over[k.as_str()];
        let same = matches!((v, o), (Value::Bool(_), Value::Bool(_)) | (Value::Number(_), Value::Number(_)) | (Value::String(_), Value::String(_)));
        out.insert(k.clone(), if v.is_object() { merge(v, o) } else { if same { o } else { v }.clone() });
    }
    Value::Object(out)
}

/// `%LOCALAPPDATA%\ClauDive\settings.json`; `CLAUDIVE_LIVE_SETTINGS` names another file (tests).
pub fn path() -> PathBuf {
    if let Some(p) = std::env::var_os("CLAUDIVE_LIVE_SETTINGS") {
        return p.into();
    }
    PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_else(|| ".".into())).join("ClauDive").join("settings.json")
}

fn beside(file: &Path, ending: &str) -> PathBuf {
    let mut p = file.as_os_str().to_owned();
    p.push(ending);
    p.into()
}

pub fn load(file: &Path) -> Value {
    let Ok(raw) = std::fs::read(file) else { return defaults().clone() };
    let raw = String::from_utf8_lossy(&raw);
    let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).unwrap_or(Value::Null);
    if v["version"].as_f64() != Some(VERSION as f64) {
        // unreadable or from another version: keep the user's file, go on with what is still valid
        let kind = match &v["version"] {
            _ if !v.is_object() => "broken".to_string(),
            Value::Number(n) => format!("v{n}"),
            _ => "vunknown".to_string(),
        };
        let _ = std::fs::copy(file, beside(file, &format!(".{kind}.bak")));
    }
    let mut s = merge(defaults(), &v);
    s["version"] = json!(VERSION);
    s
}

pub fn save(s: &Value, file: &Path) -> io::Result<()> {
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = beside(file, &format!(".{}.tmp", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(s)?)?;
    std::fs::rename(&tmp, file)
}

/// The settings in force: 'lite' gives up what costs memory or drawing, never anything about stopping or safety.
pub fn effective(mut s: Value, memory_gb: f64, cores: usize) -> Value {
    let lite = s["profile"] == "lite" || (s["profile"] == "auto" && (memory_gb < 9.0 || cores <= 4));
    s["lite"] = json!(lite);
    if lite {
        if s["keepWarmMinutes"].as_f64().unwrap_or(0.0) > 2.0 {
            s["keepWarmMinutes"] = json!(2);
        }
        if s["pointer"]["mode"] == "animated" {
            s["pointer"]["mode"] = json!("instant");
        }
    }
    s
}

/// The virtual key code of a push-to-talk key, 0 for a name that is not allowed.
pub fn voice_key_code(name: &str) -> u32 {
    match name {
        "RightCtrl" => 0xA3,
        "RightShift" => 0xA1,
        "RightAlt" => 0xA5,
        "Pause" => 0x13,
        "ScrollLock" => 0x91,
        "Insert" => 0x2D,
        "Menu" => 0x5D,
        _ => (1..=24).find(|n| name == format!("F{n}")).map_or(0, |n| 0x6F + n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_bad_files_and_other_versions() {
        let dir = std::env::temp_dir().join(format!("claudive-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("s.json");
        assert_eq!(&load(&f), defaults());
        assert_eq!(defaults()["consent"], json!({"narration": false, "microphone": false, "cloudSpeech": false}));
        let mut haiku = defaults().clone();
        haiku["model"] = json!("claude-haiku-5-5");
        save(&haiku, &f).unwrap();
        assert_eq!(load(&f)["model"], "claude-haiku-5-5");
        std::fs::write(&f, "{ nonsense").unwrap();
        assert_eq!(&load(&f), defaults());
        assert!(dir.join("s.json.broken.bak").exists());
        std::fs::write(&f, r#"{"version": 0, "effort": "medium", "junk": 1, "followUpSeconds": "x"}"#).unwrap();
        let s = load(&f);
        assert_eq!(s["effort"], "medium");
        assert_eq!(s["version"], 1);
        assert_eq!(s["followUpSeconds"], 20);
        assert!(s.get("junk").is_none());
        assert!(dir.join("s.json.v0.bak").exists());
        assert_eq!(merge(&json!({"a": {"b": 1}}), &json!({"a": 5}))["a"]["b"], 1);
        assert_eq!(voice_key_code("RightCtrl"), 0xA3);
        assert_eq!(voice_key_code("F9"), 0x78);
        assert_eq!(voice_key_code("A"), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_small_pc_gets_the_light_profile_and_may_be_told_otherwise() {
        let with = |profile: &str| {
            let mut s = defaults().clone();
            s["profile"] = json!(profile);
            s
        };
        let small = effective(with("auto"), 7.9, 4);
        assert_eq!(small["pointer"]["mode"], "instant");
        assert_eq!(small["keepWarmMinutes"], 2);
        assert_eq!(effective(with("auto"), 16.0, 6)["pointer"]["mode"], "animated");
        assert_eq!(effective(with("balanced"), 7.9, 4)["lite"], false);
        assert_eq!(effective(with("lite"), 16.0, 6)["lite"], true);
    }
}
