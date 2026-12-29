//! With the real models, so only when they're there:
//! `VISOR_SPEECH_MODELS=<folder> cargo test -p visor-speech -- --ignored`,
//! where the folder also has `en.wav` and `es.wav` (16 kHz, one channel, the
//! texts below read aloud, for example with macOS's `say`).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use visor_speech::{Language, Model, Said, Speech};

const RATE: u64 = visor_media::listen::LISTEN_RATE as u64;

fn models() -> PathBuf {
    std::env::var_os("VISOR_SPEECH_MODELS")
        .expect("VISOR_SPEECH_MODELS")
        .into()
}

fn wav(name: &str) -> Vec<f32> {
    let b = std::fs::read(models().join(name)).unwrap();
    let data = b.windows(4).position(|w| w == b"data").unwrap() + 8;
    let samples = b[data..].as_chunks::<2>().0.iter();
    samples
        .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
        .collect()
}

fn hear(speech: &mut Speech, sound: &[f32], language: &mut Language) -> Vec<Said> {
    let len = sound.len() as u64 * 1_000_000 / RATE;
    let mut read = |at: u64, len: u64| {
        let from = (at * RATE / 1_000_000) as usize;
        let to = ((at + len) * RATE / 1_000_000) as usize;
        Ok(sound[from..to.min(sound.len())].to_vec())
    };
    speech
        .hear(
            len,
            &mut read,
            language,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap()
}

/// Faint noise, as a quiet room's, which the engine alone hears words in.
fn quiet(seconds: u64) -> Vec<f32> {
    let mut x = 1u32;
    (0..seconds * RATE)
        .map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 16) as f32 / 65536.0 * 0.02 - 0.01
        })
        .collect()
}

#[test]
#[ignore = "needs the speech models"]
fn english_and_spanish_are_heard_and_silence_isnt() {
    let mut speech = Speech::load(&models(), Model::Small).unwrap();
    let (en, es) = (wav("en.wav"), wav("es.wav"));

    let mut language = Language::default();
    let lines = hear(&mut speech, &en, &mut language);
    for l in &lines {
        println!(
            "{:7.2} {:7.2} {}",
            l.start as f64 / 1e6,
            l.end as f64 / 1e6,
            l.text
        );
    }
    assert_eq!(language.heard.as_deref(), Some("en"));
    let text = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(text.contains("the system sends a reminder to the account owner"));
    assert!(lines.windows(2).all(|w| w[0].end <= w[1].start + 200_000));

    // After more than a block of quiet, where it's said.
    let mut sound = quiet(75);
    sound.extend(&es);
    sound.extend(quiet(20));
    let mut language = Language::default();
    let lines = hear(&mut speech, &sound, &mut language);
    for l in &lines {
        println!(
            "{:7.2} {:7.2} {}",
            l.start as f64 / 1e6,
            l.end as f64 / 1e6,
            l.text
        );
    }
    assert_eq!(language.heard.as_deref(), Some("es"));
    let first = lines[0].start as f64 / 1e6;
    assert!((74.7..76.0).contains(&first), "{first}");
    assert!(lines.last().unwrap().end <= 87_000_000);

    // Another language than before is heard, not translated.
    let mut language = Language {
        picked: None,
        heard: Some("en".into()),
    };
    let lines = hear(&mut speech, &es, &mut language);
    assert!(lines[0].text.starts_with("Hola"), "{}", lines[0].text);

    let mut language = Language::default();
    assert_eq!(hear(&mut speech, &quiet(20), &mut language), []);
    assert_eq!(language, Language::default());
}
