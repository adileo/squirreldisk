//! Tiny procedural sound effects – no audio files shipped.

use rodio::buffer::SamplesBuffer;
use rodio::Source;
use std::f32::consts::TAU;
use std::num::NonZero;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SR: u32 = 44_100;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Sfx {
    /// Something dropped into the collector.
    Plop,
    /// One item deleted.
    Crunch,
    /// All deletions done.
    Success,
    /// Zoom in / out.
    Blip,
    BlipDown,
    Error,
    /// Drag started.
    Pick,
}

/// The sound effects and the audio output.
///
/// The output is opened only to play a sound and closed again after
/// [`IDLE`]: an open output streams silence the whole time, so the system
/// treats the app as playing audio (Bluetooth headphones stay tied to this
/// computer), and a broken one can report an error on every buffer (#103).
/// Errors close it without a word, and it is tried again only after
/// [`RETRY`].
pub struct Sounds {
    sink: Option<rodio::MixerDeviceSink>,
    /// Set from the audio thread when the open output reports an error.
    failed: Arc<AtomicBool>,
    /// No new attempt to open an output before this, after a failure.
    retry_at: Option<Instant>,
    /// When the last sound started.
    used: Instant,
    ctx: Option<eframe::egui::Context>,
    bank: Vec<(Sfx, Vec<f32>)>,
    last: std::collections::HashMap<Sfx, Instant>,
}

/// Silence after which the output is closed.
const IDLE: Duration = Duration::from_secs(30);
/// Wait before trying an output that failed again.
const RETRY: Duration = Duration::from_secs(60);

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

fn samples(secs: f32) -> usize {
    (secs * SR as f32) as usize
}

fn plop() -> Vec<f32> {
    let n = samples(0.18);
    let mut phase = 0.0f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / SR as f32;
            let f = 180.0 + 700.0 * (-t * 28.0).exp();
            phase += TAU * f / SR as f32;
            let env = (1.0 - (-t * 400.0).exp()) * (-t * 22.0).exp();
            phase.sin() * env * 0.8
        })
        .collect()
}

fn crunch() -> Vec<f32> {
    let n = samples(0.32);
    let mut rng = Rng(0x9E3779B9);
    let mut lp = 0.0f32;
    let mut phase = 0.0f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / SR as f32;
            // crackly noise: sparse impulses through a sweeping low-pass
            let grain = if rng.next() > 0.55 { rng.next() } else { rng.next() * 0.2 };
            let cutoff = 0.05 + 0.5 * (-t * 9.0).exp();
            lp += (grain - lp) * cutoff;
            let noise = lp * (-t * 11.0).exp() * 1.6;
            // low thump
            phase += TAU * (90.0 + 60.0 * (-t * 30.0).exp()) / SR as f32;
            let thump = phase.sin() * (-t * 25.0).exp() * 0.7;
            (noise + thump).clamp(-1.0, 1.0) * 0.8
        })
        .collect()
}

fn success() -> Vec<f32> {
    let notes = [523.25f32, 659.25, 783.99, 1046.5];
    let step = 0.085;
    let n = samples(step * notes.len() as f32 + 0.5);
    let mut out = vec![0.0f32; n];
    for (k, f) in notes.iter().enumerate() {
        let start = samples(step * k as f32);
        for i in start..n {
            let t = (i - start) as f32 / SR as f32;
            let env = (1.0 - (-t * 300.0).exp()) * (-t * 6.0).exp();
            let s = (TAU * f * t).sin() * 0.6 + (TAU * f * 2.0 * t).sin() * 0.15 + (TAU * f * 3.0 * t).sin() * 0.06;
            out[i] += s * env * 0.35;
        }
    }
    out
}

fn blip(up: bool) -> Vec<f32> {
    let n = samples(0.09);
    let mut phase = 0.0f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / SR as f32;
            let k = t / 0.09;
            let f = if up { 520.0 + 380.0 * k } else { 900.0 - 380.0 * k };
            phase += TAU * f / SR as f32;
            let env = (1.0 - (-t * 500.0).exp()) * (1.0 - k).powf(2.0);
            (phase.sin() * 0.7 + (phase * 2.0).sin() * 0.1) * env * 0.35
        })
        .collect()
}

fn error() -> Vec<f32> {
    let n = samples(0.35);
    (0..n)
        .map(|i| {
            let t = i as f32 / SR as f32;
            let f = if t < 0.15 { 220.0 } else { 175.0 };
            let lt = if t < 0.15 { t } else { t - 0.15 };
            let env = (1.0 - (-lt * 400.0).exp()) * (-lt * 14.0).exp();
            let x = (TAU * f * t).sin();
            (x.signum() * 0.25 + x * 0.5) * env * 0.4
        })
        .collect()
}

fn pick() -> Vec<f32> {
    let n = samples(0.06);
    let mut rng = Rng(12345);
    let mut lp = 0.0;
    (0..n)
        .map(|i| {
            let t = i as f32 / SR as f32;
            lp += (rng.next() - lp) * 0.35;
            let tone = (TAU * 1400.0 * t).sin() * 0.3;
            (lp * 0.8 + tone) * (-t * 70.0).exp() * 0.5
        })
        .collect()
}

impl Sounds {
    /// `ctx` is woken to close the output when it fails or falls silent.
    pub fn new(ctx: Option<eframe::egui::Context>) -> Self {
        let bank = vec![
            (Sfx::Plop, plop()),
            (Sfx::Crunch, crunch()),
            (Sfx::Success, success()),
            (Sfx::Blip, blip(true)),
            (Sfx::BlipDown, blip(false)),
            (Sfx::Error, error()),
            (Sfx::Pick, pick()),
        ];
        Sounds { sink: None, failed: Arc::new(AtomicBool::new(false)), retry_at: None, used: Instant::now(), ctx, bank, last: Default::default() }
    }

    /// Whether the audio output is open.
    #[cfg(test)]
    fn is_open(&self) -> bool {
        self.sink.is_some()
    }

    /// Opens the default output if it isn't open, unless one failed lately.
    fn open(&mut self) -> bool {
        if self.sink.is_some() {
            return true;
        }
        if self.retry_at.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        let failed = Arc::new(AtomicBool::new(false));
        let (flag, ctx) = (failed.clone(), self.ctx.clone());
        // Called on the audio thread, possibly for every buffer: note it,
        // wake the app once to close the output, print nothing.
        let on_error = move |_| {
            if !flag.swap(true, Ordering::Relaxed) {
                if let Some(c) = &ctx {
                    c.request_repaint();
                }
            }
        };
        let opened = rodio::DeviceSinkBuilder::from_default_device().and_then(|b| b.with_error_callback(on_error).open_sink_or_fallback());
        match opened {
            Ok(mut sink) => {
                sink.log_on_drop(false);
                self.sink = Some(sink);
                self.failed = failed;
                self.retry_at = None;
                true
            }
            Err(_) => {
                self.retry_at = Some(Instant::now() + RETRY);
                false
            }
        }
    }

    /// Closes the output once it has failed or been silent for [`IDLE`].
    /// Called every frame.
    pub fn tick(&mut self) {
        if self.sink.is_none() {
            return;
        }
        if self.failed.load(Ordering::Relaxed) {
            self.sink = None;
            self.retry_at = Some(Instant::now() + RETRY);
        } else if self.used.elapsed() >= IDLE {
            self.sink = None;
        }
    }

    /// Closes the output now (sounds were turned off).
    pub fn close(&mut self) {
        self.sink = None;
    }

    pub fn play(&mut self, sfx: Sfx, volume: f32) {
        // Avoid machine-gun repetition.
        let now = Instant::now();
        if let Some(t) = self.last.get(&sfx) {
            if now.duration_since(*t).as_millis() < 45 {
                return;
            }
        }
        if !self.open() {
            return;
        }
        self.last.insert(sfx, now);
        self.used = now;
        if let Some(c) = &self.ctx {
            c.request_repaint_after(IDLE + Duration::from_millis(100));
        }
        if let (Some(sink), Some((_, data))) = (&self.sink, self.bank.iter().find(|(s, _)| *s == sfx)) {
            let src = SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(SR).unwrap(), data.clone()).amplify(volume);
            sink.mixer().add(src);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_opens_only_to_play() {
        let mut s = Sounds::new(None);
        assert!(!s.is_open(), "opened at start");
        s.tick();
        assert!(!s.is_open());
        // whether this machine has an audio output or not, a failed output
        // closes and isn't tried again at once
        s.play(Sfx::Blip, 0.0);
        if s.is_open() {
            s.failed.store(true, Ordering::Relaxed);
            s.tick();
            assert!(!s.is_open(), "still open after an error");
        }
        s.play(Sfx::Plop, 0.0);
        assert!(!s.is_open(), "reopened right after a failure");
    }

    #[test]
    fn silent_output_closes() {
        let mut s = Sounds::new(None);
        s.play(Sfx::Blip, 0.0);
        if s.is_open() {
            s.used = Instant::now() - IDLE;
            s.tick();
            assert!(!s.is_open());
        }
    }
}
