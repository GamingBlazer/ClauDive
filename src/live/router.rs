//! What to do with a sentence of the user, without a model: stop and a few plain commands are done here at once, all the
//! rest goes to Claude. Only whole sentences match; anything uncertain is Claude's.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};
use windows::Win32::Globalization::{NormalizationC, NormalizeString};

/// A pattern whose `\b` looks at ASCII letters only, so that it also ends a word before Tamil letters.
pub fn re(p: &str) -> Regex {
    Regex::new(&p.replace(r"\b", r"(?-u:\b)")).expect("pattern")
}

macro_rules! pattern {
    ($name:ident, $p:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| re($p));
    };
}

pattern!(PUNCTUATION, r#"[.,!?;:"]+"#);
pattern!(CALLED, r"^(?:(?:hey|ok|okay) )?claude ");
pattern!(STOP, r"^(?:stop|cancel|abort|halt|stop (?:it|now|that|everything|the task|working)|cancel (?:it|that|the task|everything)|emergency stop|niruthu|niruththu|nippatu|stop pannu|cancel pannu|நிறுத்து|நிறுத்துங்க)(?: (?:stop|now|stop now))*$");
pattern!(PAUSE, r"^(?:pause|pause (?:it|the task|now)|wait|wait a (?:moment|minute|second)|hold on|one (?:moment|second)|konjam iru|pause pannu)$");
pattern!(RESUME, r"^(?:resume|continue|go on|go ahead|carry on|keep going|resume (?:it|the task)|continue (?:it|the task)|continue pannu)$");
pattern!(ALLOW, r"^(?:yes|yes (?:go ahead|do it|continue)|do it|ok|okay|sure|aama|sari)$");
pattern!(QUIET, r"^(?:be quiet|stop (?:talking|speaking)|mute (?:yourself|voice|speaker|the voice)|quiet|shut up)$");
pattern!(SPEAK, r"^(?:speak|speak again|unmute|unmute (?:yourself|voice|speaker)|voice on)$");
pattern!(DEAF, r"^(?:mute (?:the )?(?:mic|microphone)|stop listening|mic off)$");
pattern!(HIDE, r"^(?:hide|hide (?:yourself|the panel))$");
pattern!(SHOW, r"^(?:show (?:yourself|the panel))$");
pattern!(SCROLL, r"^scroll (up|down|left|right)(?: (a little|a lot))?$");
pattern!(SWITCH, r"^(?:switch|go) to (.{2,40})$");
pattern!(OPEN, r"^(?:open|start|launch) (.{2,40})$");
pattern!(MORE_THAN_A_NAME, r"\b(?:and|then|the|my|a|file|folder|page|site|tab|new|menu)\b");
pattern!(REDIRECT, r"^(?:forget (?:that|it|this)|leave (?:that|it|this)|never ?mind|drop (?:that|it)|new task|adha vidu|athu vendam|adhu vendam)\b");
pattern!(CORRECTION, r"^(?:no\b|not (?:that|this|there)|wrong|actually|instead|i (?:meant|said)|that s wrong|that is wrong|illa\b|illai\b|adhu illa|undo)");
pattern!(QUESTION, r"^(?:what|why|how|when|where|who|which|is|are|was|were|did|do|does|has|have|enna|yen|en|epdi|eppadi|eppo|enga|evlo)\b");

/// One form for characters that can be written in two ways.
fn nfc(s: &str) -> String {
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut b = vec![0u16; w.len() * 3 + 16];
    match unsafe { NormalizeString(NormalizationC, &w, Some(&mut b)) } {
        n if n > 0 && !w.is_empty() => String::from_utf16_lossy(&b[..n as usize]),
        _ => s.to_string(),
    }
}

fn clean(text: &str) -> String {
    let t = nfc(&text.to_lowercase());
    let t = PUNCTUATION.replace_all(&t, " ").split_whitespace().collect::<Vec<_>>().join(" ");
    let t = CALLED.replace(&t, "");
    let t = t.strip_prefix("please ").unwrap_or(&t);
    t.strip_suffix(" please").unwrap_or(t).trim().to_string()
}

/// Letters, numbers and what a program's name has besides. Tamil vowel signs are marks, not letters.
fn is_name(s: &str) -> bool {
    s.chars().all(|c| matches!(c, ' ' | '.' | '+' | '-') || c.is_alphanumeric() && !matches!(c, '\u{b82}' | '\u{bbe}'..='\u{bcd}' | '\u{bd7}'))
}

/// Stops count in unfinished speech too, and never need a model.
pub fn is_stop(text: &str) -> bool {
    STOP.is_match(&clean(text))
}

/// What the user is known to be answering or talking over.
#[derive(Clone, Copy, Default)]
pub struct Situation {
    /// a task is running
    pub busy: bool,
    pub paused: bool,
    /// Claude waits for an answer
    pub asked: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Route {
    None,
    Stop,
    Pause,
    Resume,
    Speaker(bool),
    MicOff,
    Panel(bool),
    /// done at once with a desktop tool; `say` first when it is not empty
    Tool { tool: &'static str, args: Value, say: String },
    Answer,
    Task,
    Redirect,
    Correction,
    Question,
    Addition,
}

impl Route {
    /// For the log and the notes to Claude.
    pub fn name(&self) -> &'static str {
        match self {
            Route::None => "none",
            Route::Stop => "stop",
            Route::Pause => "pause",
            Route::Resume => "resume",
            Route::Speaker(_) => "speaker",
            Route::MicOff => "mic",
            Route::Panel(_) => "panel",
            Route::Tool { .. } => "tool",
            Route::Answer => "answer",
            Route::Task => "task",
            Route::Redirect => "redirect",
            Route::Correction => "correction",
            Route::Question => "question",
            Route::Addition => "addition",
        }
    }
}

/// What a finished sentence asks for.
pub fn route(text: &str, now: Situation) -> Route {
    let t = clean(text);
    let is = |r: &Regex| r.is_match(&t);
    if t.is_empty() {
        return Route::None;
    }
    if is(&STOP) {
        return Route::Stop;
    }
    if is(&PAUSE) && now.busy && !now.asked {
        return Route::Pause;
    }
    if is(&RESUME) && now.paused {
        return Route::Resume;
    }
    if is(&QUIET) || is(&SPEAK) {
        return Route::Speaker(is(&SPEAK));
    }
    if is(&DEAF) {
        return Route::MicOff;
    }
    if is(&HIDE) || is(&SHOW) {
        return Route::Panel(is(&SHOW));
    }
    if now.asked {
        return Route::Answer;
    }
    if now.paused && is(&ALLOW) {
        return Route::Resume;
    }
    // screen commands only while Claude is not working: two hands on one mouse would spoil both
    if !now.busy {
        if let Some(m) = SCROLL.captures(&t) {
            let amount = match m.get(2).map(|a| a.as_str()) {
                Some("a little") => 2,
                Some(_) => 15,
                None => 5,
            };
            return Route::Tool { tool: "scroll", args: json!({"direction": &m[1], "amount": amount}), say: String::new() };
        }
        let name = |r: &Regex| r.captures(&t).map(|m| m[1].to_string()).filter(|n| is_name(n));
        if let Some(n) = name(&SWITCH) {
            return Route::Tool { tool: "focus_window", args: json!({"name": n}), say: String::new() };
        }
        if let Some(n) = name(&OPEN).filter(|n| !MORE_THAN_A_NAME.is_match(n)) {
            return Route::Tool { tool: "open_app", args: json!({"name": n}), say: format!("Opening {n}") };
        }
        return Route::Task;
    }
    if is(&REDIRECT) {
        return Route::Redirect;
    }
    if is(&CORRECTION) {
        return Route::Correction;
    }
    if text.trim_end().ends_with('?') || is(&QUESTION) {
        return Route::Question;
    }
    Route::Addition
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_is_recognised_anywhere_and_only_as_a_whole_sentence() {
        for t in ["Stop", "stop!", "Claude, stop.", "please stop", "stop stop", "cancel the task", "niruthu", "நிறுத்து"] {
            assert!(is_stop(t), "{t}");
        }
        for t in ["stop the music in Spotify", "the bus stop", "don't stop", "non-stop", "cancel my subscription", ""] {
            assert!(!is_stop(t), "{t}");
        }
    }

    #[test]
    fn while_claude_works() {
        let b = |t| route(t, Situation { busy: true, ..Default::default() });
        assert_eq!(b("What are you doing?"), Route::Question);
        assert_eq!(b("enna pannura"), Route::Question);
        assert_eq!(b("can you also make it bold"), Route::Addition);
        assert_eq!(b("and save it as a PDF"), Route::Addition);
        assert_eq!(b("No, the other one"), Route::Correction);
        assert_eq!(b("actually use blue"), Route::Correction);
        assert_eq!(b("forget that, open the calculator instead"), Route::Redirect);
        assert_eq!(b("wait"), Route::Pause);
        assert_eq!(b("scroll down"), Route::Addition); // two hands on one mouse: Claude's
        assert_eq!(b("notepad"), Route::Addition);
    }

    #[test]
    fn while_claude_does_not_work() {
        let r = |t| route(t, Situation::default());
        let tool = |t| match r(t) {
            Route::Tool { tool, args, .. } => (tool, args),
            other => panic!("{t}: {other:?}"),
        };
        assert_eq!(r("scroll down a lot"), Route::Tool { tool: "scroll", args: json!({"direction": "down", "amount": 15}), say: String::new() });
        assert_eq!(tool("open Notepad").1["name"], "notepad");
        assert_eq!(r("open the file from yesterday"), Route::Task);
        assert_eq!(r("open notepad and write hello"), Route::Task);
        assert_eq!(tool("switch to photoshop").0, "focus_window");
        assert_eq!(r("make the title bigger"), Route::Task);
        assert_eq!(route("continue", Situation { paused: true, ..Default::default() }), Route::Resume);
        assert_eq!(r("continue"), Route::Task);
        assert_eq!(route("yes", Situation { asked: true, ..Default::default() }), Route::Answer);
        assert_eq!(route("wait", Situation { busy: true, asked: true, paused: false }), Route::Answer);
        assert_eq!(route("stop", Situation { asked: true, ..Default::default() }), Route::Stop);
        // the two ways to write é are one name
        assert_eq!(tool("open cafe\u{301}").1["name"], "caf\u{e9}");
        assert_eq!(r("open நிறம்"), Route::Task);
    }
}
