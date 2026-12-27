//! Background music and the sound of a click, made here from plain waves.
//!
//! Nothing is recorded or taken from elsewhere, so it can go into any video.

use crate::project::Tune;
use crate::sound::RATE;
use std::f32::consts::TAU;
use std::sync::{Arc, Mutex, PoisonError};

/// Left and right values after each other.
pub type Samples = Arc<[f32]>;

const HZ: f32 = RATE as f32;

/// A tune that can be played round and round.
#[must_use]
pub fn tune(tune: Tune) -> Samples {
    static LAST: Mutex<Option<(Tune, Samples)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    match &*last {
        Some((made, samples)) if *made == tune => samples.clone(),
        _ => {
            let samples: Samples = match tune {
                Tune::Calm => calm(),
                Tune::Bright => bright(),
                Tune::Steady => steady(),
            }
            .into();
            *last = Some((tune, samples.clone()));
            samples
        }
    }
}

/// One press of a mouse button.
#[must_use]
pub fn click() -> Samples {
    let mut noise = Noise(7);
    let mut low = 0.;
    let press = (0..(HZ * 0.05) as usize).map(|n| {
        let t = n as f32 / HZ;
        // A short tick, the body of the button, and its way back up.
        let tick = |t: f32, noise: f32| {
            if t < 0. {
                return 0.;
            }
            let body = (TAU * 1900. * t).sin() * (-t * 420.).exp();
            let deep = (TAU * 420. * t).sin() * (-t * 190.).exp();
            0.5 * body + 0.35 * deep + 0.4 * noise * (-t * 900.).exp()
        };
        let white = noise.next();
        low += 0.5 * (white - low);
        tick(t, white - low) + 0.35 * tick(t - 0.022, white - low)
    });
    press.flat_map(|value| [value * 0.5; 2]).collect()
}

struct Noise(u32);

impl Noise {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as f32 / u32::MAX as f32 * 2. - 1.
    }
}

fn wave(overtones: &[f32]) -> Vec<f32> {
    (0..=2048)
        .map(|n| {
            let at = n as f32 / 2048. * TAU;
            let tones = (1..).zip(overtones);
            tones.map(|(k, loud)| (at * k as f32).sin() * loud).sum()
        })
        .collect()
}

// Where a tune is put together. What rings on past its end is heard at the
// beginning, so that it goes round without a seam.
struct Tape {
    dry: Vec<f32>,
    room: Vec<f32>,
    beat: f32,
}

struct Voice<'a> {
    wave: &'a [f32],
    loud: f32,
    side: f32,
    // Seconds to come in, and to fade once it is let go.
    rise: f32,
    fall: f32,
    // How fast it fades while it is held, per second.
    fades: f32,
    room: f32,
}

impl Tape {
    fn new(beats: usize, pace: f32) -> Self {
        let beat = 60. / pace;
        let long = (beats as f32 * beat * HZ) as usize * 2;
        Self {
            dry: vec![0.; long],
            room: vec![0.; long],
            beat,
        }
    }

    fn add(&mut self, at: usize, value: f32, side: f32, room: f32) {
        let at = at * 2 % self.dry.len();
        for (side, n) in [((1. - side) / 2., at), ((1. + side) / 2., at + 1)] {
            let value = value * side.sqrt() * std::f32::consts::SQRT_2;
            self.dry[n] += value;
            self.room[n] += value * room;
        }
    }

    fn note(&mut self, voice: &Voice<'_>, key: f32, at: f32, beats: f32) {
        let (start, held) = ((at * self.beat * HZ) as usize, beats * self.beat);
        let step = 261.63 * (key / 12.).exp2() / HZ * 2048.;
        let mut place = 0.;
        for n in 0..((held + voice.fall) * HZ) as usize {
            let t = n as f32 / HZ;
            let rise = (t / voice.rise).min(1.);
            let fall = 1. - ((t - held) / voice.fall).clamp(0., 1.);
            let level = rise * rise * (3. - 2. * rise) * fall * fall * (-t * voice.fades).exp();
            let i = place as usize;
            let value = voice.wave[i] + (voice.wave[i + 1] - voice.wave[i]) * (place - i as f32);
            place = (place + step) % 2048.;
            self.add(
                start + n,
                value * level * voice.loud,
                voice.side,
                voice.room,
            );
        }
    }

    fn chord(&mut self, wave: &[f32], keys: &[i32], at: f32, beats: f32, loud: f32) {
        for (n, key) in keys.iter().enumerate() {
            for side in [-1., 1.] {
                let voice = Voice {
                    wave,
                    loud,
                    side: side * 0.7,
                    rise: 0.9,
                    fall: 1.4,
                    fades: 0.,
                    room: 0.6,
                };
                let off = side * (0.05 + 0.012 * n as f32);
                self.note(&voice, *key as f32 + off, at, beats);
            }
        }
    }

    fn drum(&mut self, at: f32, loud: f32) {
        let start = (at * self.beat * HZ) as usize;
        let mut turn = 0.;
        for n in 0..(HZ * 0.3) as usize {
            let t = n as f32 / HZ;
            turn += TAU * (46. + 70. * (-t * 38.).exp()) / HZ;
            let value = turn.sin() * (-t * 13.).exp() * (t * 900.).min(1.);
            self.add(start + n, value * loud, 0., 0.05);
        }
    }

    fn brush(&mut self, at: f32, loud: f32, side: f32, noise: &mut Noise) {
        let start = (at * self.beat * HZ) as usize;
        let mut low = 0.;
        for n in 0..(HZ * 0.07) as usize {
            let t = n as f32 / HZ;
            let white = noise.next();
            low += 0.62 * (white - low);
            let value = (white - low) * (-t * 70.).exp() * (t * 700.).min(1.);
            self.add(start + n, value * loud, side, 0.25);
        }
    }

    // Repeats itself quieter after `beats`.
    fn echo(&mut self, beats: f32, level: f32) {
        let by = (beats * self.beat * HZ) as usize * 2;
        let (long, before) = (self.room.len(), self.room.clone());
        for (n, value) in before.iter().enumerate() {
            // Each time on the other side.
            self.room[(n + by + 1) % long] += value * level;
            self.room[(n + by * 2) % long] += value * level * level;
        }
    }

    fn finish(mut self, wet: f32, soft: f32) -> Vec<f32> {
        const COMBS: [usize; 4] = [1687, 1601, 2053, 2251];
        const PASSES: [usize; 2] = [347, 113];
        let count = self.dry.len() / 2;
        for side in 0..2 {
            let mut combs = COMBS.map(|size| (vec![0_f32; size + side * 23], 0, 0.));
            let mut passes = PASSES.map(|size| (vec![0_f32; size + side * 11], 0));
            let mut low = 0.;
            // The first round only fills the room.
            for n in 0..count * 2 {
                let i = n % count * 2 + side;
                let mut sum = 0.;
                for (line, at, dull) in &mut combs {
                    let old = line[*at];
                    *dull += 0.55 * (old - *dull);
                    line[*at] = self.room[i] + *dull * 0.86;
                    *at = (*at + 1) % line.len();
                    sum += old * 0.25;
                }
                for (line, at) in &mut passes {
                    let old = line[*at];
                    line[*at] = sum + old * 0.5;
                    sum = old - sum * 0.5;
                    *at = (*at + 1) % line.len();
                }
                low += soft * (self.dry[i] + sum * wet - low);
                if n >= count {
                    self.dry[i] = low;
                }
            }
        }
        let power = self.dry.iter().map(|value| value * value).sum::<f32>();
        let level = 0.085 / (power / self.dry.len() as f32).sqrt().max(1e-6);
        self.dry
            .iter()
            .map(|value| (value * level).tanh())
            .collect()
    }
}

fn calm() -> Vec<f32> {
    let mut tape = Tape::new(32, 72.);
    let pad = wave(&[1., 0.32, 0.16, 0.07, 0.03]);
    let bell = wave(&[1., 0.1, 0.24, 0., 0.05]);
    let chords: [&[i32]; 4] = [
        &[-19, -7, 0, 4],
        &[-15, -8, -5, 4],
        &[-22, -10, -3, 5],
        &[-17, -5, 2, 7],
    ];
    for (n, keys) in chords.into_iter().cycle().take(8).enumerate() {
        tape.chord(&pad, keys, n as f32 * 4., 3.7, 0.11);
    }
    let song: [(f32, i32); 14] = [
        (0., 16),
        (1.5, 12),
        (3., 7),
        (5., 9),
        (6.5, 12),
        (8., 14),
        (9.5, 9),
        (12., 14),
        (16., 19),
        (17.5, 16),
        (19., 12),
        (22., 16),
        (24.5, 14),
        (28., 11),
    ];
    for (n, (at, key)) in song.into_iter().enumerate() {
        let voice = Voice {
            wave: &bell,
            loud: 0.16,
            side: if n % 2 == 0 { -0.35 } else { 0.35 },
            rise: 0.006,
            fall: 1.2,
            fades: 2.4,
            room: 0.8,
        };
        tape.note(&voice, key as f32, at, 2.);
    }
    tape.echo(1.5, 0.4);
    tape.finish(0.55, 0.5)
}

fn bright() -> Vec<f32> {
    let mut tape = Tape::new(32, 112.);
    let pluck = wave(&[1., 0.42, 0.22, 0.14, 0.05]);
    let pad = wave(&[1., 0.24, 0.1, 0.04]);
    let bass = wave(&[1., 0.3, 0.08]);
    let chords: [[i32; 4]; 4] = [[0, 4, 7, 14], [-5, 2, 7, 11], [-3, 4, 7, 12], [-7, 0, 5, 9]];
    let order = [0, 2, 1, 3, 2, 1, 3, 2];
    let mut noise = Noise(11);
    for (bar, keys) in chords.into_iter().cycle().take(8).enumerate() {
        let start = bar as f32 * 4.;
        tape.chord(&pad, &keys[..3], start, 3.8, 0.05);
        for (n, key) in order.into_iter().enumerate() {
            let voice = Voice {
                wave: &pluck,
                loud: if n % 4 == 0 { 0.2 } else { 0.14 },
                side: if n % 2 == 0 { -0.45 } else { 0.45 },
                rise: 0.004,
                fall: 0.25,
                fades: 6.5,
                room: 0.5,
            };
            let up = if bar >= 4 && n >= 4 { 12 } else { 0 };
            tape.note(&voice, (keys[key] + up) as f32, start + n as f32 / 2., 0.45);
        }
        for (at, long) in [(0., 1.4), (1.5, 0.45), (2.5, 1.2)] {
            let voice = Voice {
                wave: &bass,
                loud: 0.3,
                side: 0.,
                rise: 0.008,
                fall: 0.12,
                fades: 1.6,
                room: 0.03,
            };
            let low = keys[0] - if keys[0] > -5 { 24 } else { 12 };
            tape.note(&voice, low as f32, start + at, long);
        }
        for beat in 0..4 {
            tape.drum(start + beat as f32, if beat % 2 == 0 { 0.42 } else { 0.3 });
            tape.brush(start + beat as f32 + 0.5, 0.12, 0.25, &mut noise);
        }
    }
    tape.echo(0.75, 0.32);
    tape.finish(0.3, 0.72)
}

fn steady() -> Vec<f32> {
    let mut tape = Tape::new(32, 94.);
    let pad = wave(&[1., 0.4, 0.2, 0.09, 0.05]);
    let bass = wave(&[1., 0.38, 0.12]);
    let key = wave(&[1., 0.18, 0.3, 0.04]);
    let chords: [[i32; 4]; 4] = [
        [-3, 4, 7, 12],
        [-7, 0, 4, 9],
        [-12, 4, 7, 11],
        [-5, 2, 7, 9],
    ];
    let mut noise = Noise(5);
    for (bar, keys) in chords.into_iter().cycle().take(8).enumerate() {
        let start = bar as f32 * 4.;
        tape.chord(&pad, &keys[1..], start, 3.7, 0.075);
        for n in 0..8 {
            let voice = Voice {
                wave: &bass,
                loud: if n % 4 == 0 { 0.3 } else { 0.2 },
                side: 0.,
                rise: 0.006,
                fall: 0.1,
                fades: 5.,
                room: 0.04,
            };
            let low = keys[0] - if keys[0] > -7 { 24 } else { 12 };
            tape.note(&voice, low as f32, start + n as f32 / 2., 0.36);
            tape.brush(
                start + n as f32 / 2.,
                if n % 2 == 0 { 0.05 } else { 0.1 },
                -0.2,
                &mut noise,
            );
        }
        for (n, at) in [0.75, 1.5, 2.75].into_iter().enumerate() {
            let voice = Voice {
                wave: &key,
                loud: 0.11,
                side: [-0.4, 0.4, 0.][n],
                rise: 0.005,
                fall: 0.5,
                fades: 3.6,
                room: 0.8,
            };
            tape.note(&voice, (keys[3 - n % 3] + 12) as f32, start + at, 0.7);
        }
        tape.drum(start, 0.4);
        tape.drum(start + 2., 0.32);
    }
    tape.echo(0.75, 0.38);
    tape.finish(0.4, 0.55)
}
