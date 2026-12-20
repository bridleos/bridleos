//! Distribution recipe and independent acceptance examples. No client privileges.
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const CONTRACT: &str = include_str!("contract.toml");
pub const ID: &str = "generated-transpose";
pub const COMMAND: &str = "song.transpose";
// Distribution allowlist for reuse; never a grant to execute.
pub const LOCAL_SHA256: &str = "08d0c27a85a2a8ca4120da377354c2edfc8341bfb42b83aaf326c57a6aed2cb9";

mod intent;
pub use intent::matches;

// Compile a chromatic scale into twelve lookup tables, including flat aliases.
pub fn build() -> String {
    let notes = "C C# D D# E F F# G G# A A# B"
        .split_whitespace()
        .collect::<Vec<_>>();
    let tables = (0..12)
        .map(|n| {
            let mut table = BTreeMap::new();
            for scale in [
                notes.clone(),
                "C Db D Eb E F Gb G Ab A Bb B".split_whitespace().collect(),
            ] {
                for (i, note) in scale.into_iter().enumerate() {
                    table.insert(note, if n == 0 { note } else { notes[(i + n) % 12] });
                }
            }
            table
        })
        .collect::<Vec<_>>();
    include_str!("runtime.py.in").replace("@SHIFTS@", &json!(tables).to_string())
}

pub fn examples() -> Vec<(Value, Option<Value>)> {
    let before = "[Verse 1]\r\n[C/E]A G  [Am7]lyric! 🎵\n[F#]End";
    let after = "[Verse 1]\r\n[D/F#]A G  [Bm7]lyric! 🎵\n[G#]End";
    vec![
        (
            json!({"chart":before,"semitones":2}),
            Some(json!({"chart":after})),
        ),
        (
            json!({"chart":after,"semitones":-2}),
            Some(json!({"chart":before})),
        ),
        (
            json!({"chart":"[Bbmaj7/F]C","semitones":-1}),
            Some(json!({"chart":"[Amaj7/E]C"})),
        ),
        (json!({"chart":"[H/Z]","semitones":2}), None),
        (json!({"chart":"[C]","semitones":13}), None),
        (json!({"chart":"[D]","semitones":"2"}), None),
    ]
}
