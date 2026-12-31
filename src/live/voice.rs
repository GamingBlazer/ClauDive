//! Speech out and speech in, without any process or sound of their own: Claude's streamed text becomes short spoken pieces
//! in a queue that stays short and current, and the microphone is open only as long as it should be. What is to be done
//! is left in `out`; mod.rs passes it to our own exe (`--speak`, `--listen`).

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{json, Value};

use super::router::{is_stop, re};

/// Speakable form: no markup, links, paths, code or long numbers.
pub fn speakable(text: &str) -> String {
    static STEPS: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
        [
            (r"(?s)```.*?(?:```|\z)", " "),
            (r"`([^`]*)`", "$1"),
            (r"\[([^\]]+)\]\([^)]*\)", "$1"),
            (r"https?://\S+", "a link"),
            (r"\b[A-Za-z]:\\(?:[^\s\\]+\\)*([^\s\\]*)", "$1"),
            (r"\b(?:sk|pk|ghp|xox[a-z]|AKIA)[-_A-Za-z0-9]{12,}\b", "a key"),
            (r"\b[0-9](?:[ -]?[0-9]){8,}\b", "a long number"),
            (r"(?m)^\s*(?:[-*•]|[0-9]+[.)]|#+)\s+", ""),
            (r"[*_#|<>~]+", " "),
            (r"\s+", " "),
        ]
        .map(|(p, with)| (re(p), with))
        .into()
    });
    STEPS.iter().fold(text.to_string(), |t, (r, with)| r.replace_all(&t, *with).into_owned()).trim().to_string()
}

/// Collects text deltas and gives out whole sentences, or whole clauses of a long one.
#[derive(Default)]
pub struct Clauses {
    buf: String,
}

impl Clauses {
    /// Where the first sentence of `s` ends.
    fn sentence(s: &str) -> Option<usize> {
        static END: LazyLock<Regex> = LazyLock::new(|| re(r#"^(?s:.*?)(?:([.!?।]+["')\]]*)\s|\n)"#));
        END.captures(s).map(|m| m.get(1).unwrap_or(m.get(0).unwrap()).end())
    }

    pub fn push(&mut self, delta: &str) -> Vec<String> {
        // "e.g. ", "Mr. ", "3. " are no sentence ends
        static NO_END: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:\b(?:e\.g|i\.e|mr|mrs|dr|vs|no|etc)|^\s*[0-9]+)\.$"));
        static LONG: LazyLock<Regex> = LazyLock::new(|| re(r"(?s)^(.{40,}?[,;:])\s"));
        self.buf.push_str(delta);
        let mut out = Vec::new();
        while self.buf.matches("```").count() % 2 == 0 {
            // (otherwise inside a code block)
            let mut end = Self::sentence(&self.buf);
            if let Some(n) = end.filter(|&n| NO_END.is_match(&self.buf[..n])) {
                end = Self::sentence(&self.buf[n..]).map(|m| n + m);
            }
            if end.is_none() && self.buf.chars().count() > 90 {
                end = LONG.captures(&self.buf).map(|m| m[1].len());
            }
            let Some(n) = end else { break };
            out.push(self.buf[..n].trim().to_string());
            self.buf.drain(..n);
        }
        out.retain(|s| !s.is_empty());
        out
    }

    pub fn flush(&mut self) -> Option<String> {
        Some(std::mem::take(&mut self.buf).trim().to_string()).filter(|s| !s.is_empty())
    }
}

/// Progress may be dropped when speech falls behind; the others are always said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Progress,
    Result,
    Question,
    Local,
}

#[derive(PartialEq, Debug)]
pub enum Voice {
    Say(u64, String),
    Stop,
    /// speech has begun or ended
    Speaking(bool),
}

/// The queue in front of the voice.
#[derive(Default)]
pub struct Narrator {
    pub out: Vec<Voice>,
    enabled: bool,
    pub quiet: bool,
    queue: Vec<(u64, String, Kind)>,
    current: Option<u64>,
    id: u64,
    recent: HashMap<String, u64>,
}

const QUEUE: usize = 3;

impl Narrator {
    pub fn speaking(&self) -> bool {
        self.current.is_some()
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn enable(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.stop();
        }
    }

    pub fn say(&mut self, text: &str, kind: Kind, now: u64) -> bool {
        self.say_within(text, kind, now, QUEUE)
    }

    fn say_within(&mut self, text: &str, kind: Kind, now: u64, max: usize) -> bool {
        if !self.enabled || (self.quiet && kind == Kind::Progress) {
            return false;
        }
        let t = speakable(text);
        if !t.contains(char::is_alphanumeric) {
            return false;
        }
        let key: String = t.to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == ' ').collect();
        self.recent.retain(|_, at| now - *at <= 20_000);
        if self.recent.contains_key(&key) {
            return false;
        }
        self.recent.insert(key, now);
        self.id += 1;
        self.queue.push((self.id, t, kind));
        while self.queue.len() > max {
            let Some(i) = self.queue.iter().position(|q| q.2 == Kind::Progress) else { break };
            self.queue.remove(i);
        }
        self.next();
        true
    }

    fn next(&mut self) {
        if self.current.is_some() {
            return;
        }
        if self.queue.is_empty() {
            return self.out.push(Voice::Speaking(false));
        }
        let (id, text, _) = self.queue.remove(0);
        self.current = Some(id);
        self.out.extend([Voice::Say(id, text), Voice::Speaking(true)]);
    }

    /// The voice has finished sentence `id`; the late end of one that was cut off starts nothing.
    pub fn ended(&mut self, id: u64) {
        if self.current == Some(id) {
            self.current = None;
            self.next();
        }
    }

    /// The voice has gone.
    pub fn failed(&mut self) {
        self.queue.clear();
        self.current = None;
        self.out.push(Voice::Speaking(false));
    }

    /// Silence now; nothing that was waiting is said later.
    pub fn stop(&mut self) {
        self.queue.clear();
        if self.current.take().is_some() {
            self.out.extend([Voice::Stop, Voice::Speaking(false)]);
        }
    }
}

/// Sentences the recogniser should expect word for word; all of them are understood by router.rs.
const PHRASES: &[&str] = &[
    "stop", "stop it", "stop now", "cancel", "cancel the task", "pause", "wait", "wait a moment", "hold on", "continue", "resume", "go on", "go ahead", "yes", "no", "be quiet", "speak again",
    "mute the microphone", "hide the panel", "show the panel", "scroll down", "scroll up", "scroll down a little", "scroll down a lot",
];

#[derive(PartialEq, Debug)]
pub enum Heard {
    /// something to show has changed
    Change,
    Words { text: String, sure: bool },
    Fail(String),
}

/// The microphone side. Offline recognition with what Windows has; English only.
pub struct Ear {
    /// lines for `--listen`, which is started with the first of them
    pub out: Vec<Value>,
    pub listening: bool,
    pub level: f64,
    /// push-to-talk, for as long as the key is down
    pub by_key: bool,
    open: bool,
    /// a release that never arrives must not leave the microphone open
    limit: Option<u64>,
    longest: u64,
}

impl Ear {
    pub fn new() -> Ear {
        Ear { out: Vec::new(), listening: false, level: 0.0, by_key: false, open: false, limit: None, longest: 60_000 }
    }

    /// `held`: push-to-talk. Otherwise until stop().
    pub fn start(&mut self, held: bool, now: u64) {
        self.by_key = held;
        if !self.open {
            self.open = true;
            self.out.push(json!({"op": "config", "phrases": PHRASES, "dictation": true}));
        }
        self.out.push(json!({"op": "start"}));
        self.limit = Some(now + if held { self.longest } else { 10 * 60_000 });
    }

    pub fn stop(&mut self) {
        self.limit = None;
        if self.open {
            self.out.push(json!({"op": "stop"}));
        }
    }

    pub fn due(&self) -> Option<u64> {
        self.limit
    }

    pub fn tick(&mut self, now: u64) {
        if self.limit.is_some_and(|t| t <= now) {
            self.stop();
        }
    }

    fn set(&mut self, on: bool) -> Option<Heard> {
        if !on {
            self.level = 0.0;
        }
        (std::mem::replace(&mut self.listening, on) != on).then_some(Heard::Change)
    }

    /// A line of the process; None: it has ended.
    pub fn on(&mut self, m: Option<&Value>) -> Option<Heard> {
        let Some(m) = m else {
            self.open = false;
            return self.set(false);
        };
        match m["ev"].as_str()? {
            "state" => self.set(m["listening"].as_bool().unwrap_or(false)),
            "level" => {
                self.level = m["v"].as_f64().unwrap_or(0.0);
                Some(Heard::Change)
            }
            "heard" => {
                let text = m["text"].as_str()?.to_string();
                // good enough to act on? Stopping is always safe, so it needs less
                let least = if is_stop(&text) { 0.35 } else if m["command"] == true { 0.6 } else { 0.7 };
                Some(Heard::Words { sure: m["confidence"].as_f64().unwrap_or(0.0) >= least, text })
            }
            "error" => Some(Heard::Fail(m["message"].as_str().unwrap_or("").to_string())),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_comes_in_whole_sentences() {
        let mut c = Clauses::default();
        let out: Vec<String> = ["Opening the re", "port. It has 3", ".5 pages, e.g. two", " tables. Done"].iter().flat_map(|t| c.push(t)).collect();
        assert_eq!(out, ["Opening the report.", "It has 3.5 pages, e.g. two tables."]);
        assert_eq!(c.flush().as_deref(), Some("Done"));
        assert_eq!(c.flush(), None);
        // a long sentence comes in clauses, and code is held back until it is complete
        let long = "This one goes on and on without an end, because somebody has a great deal to tell, and tells it ";
        assert_eq!(c.push(long), ["This one goes on and on without an end, because somebody has a great deal to tell,"]);
        c.flush();
        assert!(c.push("```\ncode. more\n").is_empty());
    }

    #[test]
    fn nothing_unspeakable_or_secret_is_read_out() {
        assert_eq!(speakable(r"**Saved** to `C:\Users\me\Docs\report.docx`"), "Saved to report.docx");
        assert_eq!(speakable("See https://example.com/a?b=1 now"), "See a link now");
        assert_eq!(speakable("Card 4111 1111 1111 1111"), "Card a long number");
        assert_eq!(speakable("key sk-ant-abcdefghijklmnop"), "key a key");
        assert_eq!(speakable("- one\n- two"), "one two");
    }

    #[test]
    fn the_queue_stays_short_current_and_never_repeats_itself() {
        let mut n = Narrator::default();
        let mut said: Vec<String> = Vec::new();
        let mut stops = 0;
        let mut take = |n: &mut Narrator| {
            for v in n.out.drain(..) {
                match v {
                    Voice::Say(_, t) => said.push(t),
                    Voice::Stop => stops += 1,
                    Voice::Speaking(_) => {}
                }
            }
            (said.clone(), stops)
        };
        let progress = |n: &mut Narrator, t: &str, now| n.say_within(t, Kind::Progress, now, 2);
        assert!(!progress(&mut n, "hello", 0)); // off until allowed
        n.enable(true);
        for t in ["One.", "Two.", "Three.", "Four."] {
            progress(&mut n, t, 0);
        }
        n.say_within("The result.", Kind::Result, 0, 2);
        assert!(!progress(&mut n, "one", 0));
        for _ in 0..4 {
            n.ended(n.current.unwrap_or(0));
        }
        assert_eq!(take(&mut n).0, ["One.", "Four.", "The result."]);
        assert!(progress(&mut n, "One.", 30_000));
        progress(&mut n, "Later.", 30_000);
        let cut = n.current.unwrap();
        n.stop();
        assert_eq!(take(&mut n).1, 1);
        assert!(!n.speaking());
        n.ended(cut); // the late end of the cut sentence starts nothing
        assert_eq!(take(&mut n).0.len(), 4);
        n.quiet = true;
        assert!(!progress(&mut n, "Progress.", 30_000));
        assert!(n.say("Which one?", Kind::Question, 30_000));
    }

    #[test]
    fn the_microphone_closes_by_itself_when_the_release_of_the_key_is_lost() {
        let mut ear = Ear { longest: 20, ..Ear::new() };
        ear.stop(); // nothing is started for a stop
        ear.start(true, 0);
        ear.tick(19);
        assert_eq!(ear.out.len(), 2);
        ear.tick(20);
        let wrote: Vec<&str> = ear.out.iter().filter_map(|l| l["op"].as_str()).collect();
        assert_eq!(wrote, ["config", "start", "stop"]);
        assert_eq!(ear.due(), None);
    }

    #[test]
    fn a_stop_needs_less_certainty_than_anything_else() {
        let sure = |text: &str, command: bool, confidence: f64| match Ear::new().on(Some(&json!({"ev": "heard", "text": text, "command": command, "confidence": confidence}))) {
            Some(Heard::Words { sure, .. }) => sure,
            other => panic!("{other:?}"),
        };
        assert!(sure("stop", true, 0.4) && !sure("stop", true, 0.3));
        assert!(sure("scroll down", true, 0.6) && !sure("scroll down", true, 0.5));
        assert!(sure("make it bold", false, 0.7) && !sure("make it bold", false, 0.6));
    }
}
