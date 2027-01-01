//! Writes moving pictures as GIF, which can show only 255 colours at a time.
//!
//! The colours are kept for as long as they suit, and what does not change is
//! left out. Both make the file much smaller and keep it from flickering.

use gif::{DisposalMethod, Encoder, Frame, Repeat};
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::Path;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;

type Problem = Box<dyn std::error::Error + Send + Sync>;
type Color = [u8; 3];

// The number that stands for what was there before.
const SAME: u8 = 255;
const ALIKE: u8 = 3;

pub struct Gif {
    // Packs and writes while the next frame is prepared.
    writer: JoinHandle<Result<(), String>>,
    frames: SyncSender<Frame<'static>>,
    size: [usize; 2],
    rate: u32,
    count: u64,
    colors: Option<Colors>,
    // What each pixel should show since it was last written.
    shown: Vec<Color>,
    held: Option<(Frame<'static>, u64)>,
}

impl Gif {
    /// # Errors
    ///
    /// Fails when the file cannot be created.
    pub fn create(path: &Path, size: [u32; 2], rate: u32) -> Result<Self, Problem> {
        let file = BufWriter::new(File::create(path)?);
        let mut encoder = Encoder::new(file, size[0].try_into()?, size[1].try_into()?, &[])?;
        encoder.set_repeat(Repeat::Infinite)?;
        let (frames, ready) = sync_channel::<Frame<'static>>(4);
        let writer = std::thread::spawn(move || {
            let text = |error: &dyn std::error::Error| error.to_string();
            for frame in ready {
                encoder.write_frame(&frame).map_err(|error| text(&error))?;
            }
            let mut file = encoder.into_inner().map_err(|error| text(&error))?;
            file.flush().map_err(|error| text(&error))
        });
        Ok(Self {
            writer,
            frames,
            size: size.map(|side| side as usize),
            rate,
            count: 0,
            colors: None,
            shown: Vec::new(),
            held: None,
        })
    }

    /// Adds a frame of red, green, blue and cover, or shows the last one again.
    ///
    /// # Errors
    ///
    /// Fails when the frame has another size or the disk is full.
    pub fn push(&mut self, frame: Option<&[u8]>) -> Result<(), Problem> {
        if let Some(frame) = frame {
            if frame.len() != self.size[0] * self.size[1] * 4 {
                return Err("a frame of another size".into());
            }
            self.change(frame)?;
        }
        self.count += 1;
        Ok(())
    }

    fn change(&mut self, frame: &[u8]) -> Result<(), Problem> {
        let wide = self.size[0];
        let pixels = || {
            let (pixels, _) = frame.as_chunks::<4>();
            pixels.iter().map(|[r, g, b, _]| [*r, *g, *b])
        };
        let first = self.shown.is_empty();
        if first {
            self.shown = vec![[0; 3]; frame.len() / 4];
        }
        let mut changed: Vec<bool> = pixels()
            .zip(&self.shown)
            .map(|(new, old)| first || (0..3).any(|n| new[n].abs_diff(old[n]) > ALIKE))
            .collect();
        if !changed.contains(&true) {
            return Ok(());
        }
        let fits = self.colors.as_mut().is_some_and(|colors| {
            let new = pixels().zip(&changed).filter(|(_, changed)| **changed);
            colors.off(new.map(|(color, _)| color)) < 1.6 * colors.usual + 12.
        });
        if !fits {
            let mut colors = Colors::new(pixels());
            colors.usual = colors.off(pixels());
            self.colors = Some(colors);
            changed.fill(true);
        }
        let Some(colors) = &mut self.colors else {
            return Ok(());
        };

        // Only the part around everything that changed is written.
        let mut area = [wide, self.size[1], 0, 0];
        for (n, _) in changed.iter().enumerate().filter(|(_, changed)| **changed) {
            let (x, y) = (n % wide, n / wide);
            area = [
                area[0].min(x),
                area[1].min(y),
                area[2].max(x + 1),
                area[3].max(y + 1),
            ];
        }
        let [left, top, right, bottom] = area;
        let mut numbers = Vec::with_capacity((right - left) * (bottom - top));
        for y in top..bottom {
            for x in left..right {
                let n = y * wide + x;
                numbers.push(if changed[n] {
                    let color = [frame[n * 4], frame[n * 4 + 1], frame[n * 4 + 2]];
                    self.shown[n] = color;
                    colors.dithered(color, x, y)
                } else {
                    SAME
                });
            }
        }
        let frame = Frame {
            dispose: DisposalMethod::Keep,
            transparent: Some(SAME),
            left: left as u16,
            top: top as u16,
            width: (right - left) as u16,
            height: (bottom - top) as u16,
            palette: Some(colors.list.as_flattened().to_vec()),
            buffer: numbers.into(),
            ..Frame::default()
        };
        let now = self.now();
        self.write(now);
        self.held = Some((frame, now));
        Ok(())
    }

    fn now(&self) -> u64 {
        (self.count * 100 + u64::from(self.rate) / 2) / u64::from(self.rate)
    }

    fn write(&mut self, until: u64) {
        if let Some((mut frame, from)) = self.held.take() {
            let mut left = (until - from).max(1);
            while left > u64::from(u16::MAX) {
                frame.delay = u16::MAX;
                if self.frames.send(frame.clone()).is_err() {
                    return;
                }
                left -= u64::from(u16::MAX);
            }
            frame.delay = left as u16;
            // Why the writer stopped is told at the end.
            let _ = self.frames.send(frame);
        }
    }

    /// Completes the file.
    ///
    /// # Errors
    ///
    /// Fails when the last part could not be written.
    pub fn finish(mut self) -> Result<(), Problem> {
        let now = self.now();
        self.write(now);
        drop(self.frames);
        let written = self.writer.join().map_err(|_| "the writer stopped")?;
        Ok(written?)
    }
}

struct Colors {
    list: Vec<Color>,
    // The nearest one to every colour asked for so far, and `SAME` for the
    // others.
    near: Vec<u8>,
    usual: f32,
}

impl Colors {
    // Splits the colours of a picture where they differ most, until there are
    // enough groups, and takes the middle of each.
    fn new(pixels: impl Iterator<Item = Color>) -> Self {
        let mut bins = vec![([0_u64; 3], 0_u64); 1 << 15];
        for color in pixels {
            let [r, g, b] = color.map(|v| usize::from(v >> 3));
            let (sum, count) = &mut bins[r << 10 | g << 5 | b];
            for (sum, value) in sum.iter_mut().zip(color) {
                *sum += u64::from(value);
            }
            *count += 1;
        }
        let tones: Vec<Tone> = bins
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(sum, count)| Tone {
                color: sum.map(|sum| sum as f32 / *count as f32),
                // Small things need their colours too.
                weight: (*count as f32).sqrt(),
            })
            .collect();
        let mut groups = vec![Group::new(tones)];
        while groups.len() < usize::from(SAME) {
            let widest = (0..groups.len())
                .max_by(|a, b| groups[*a].spread.total_cmp(&groups[*b].spread))
                .unwrap_or(0);
            if groups[widest].spread <= 0. {
                break;
            }
            let Group {
                tones, axis, mean, ..
            } = groups.swap_remove(widest);
            let middle = mean[axis];
            let (low, high) = tones.into_iter().partition(|t| t.color[axis] < middle);
            groups.extend([low, high].map(Group::new));
        }
        let list = groups
            .iter()
            .map(|group| group.mean.map(|v| v.round() as u8));
        Self {
            list: list.collect(),
            near: vec![SAME; 1 << 18],
            usual: 0.,
        }
    }

    fn nearest(&mut self, color: Color) -> u8 {
        let [r, g, b] = color.map(|v| usize::from(v >> 2));
        let place = r << 12 | g << 6 | b;
        if self.near[place] == SAME {
            // The same for every colour in this place.
            let middle = color.map(|v| v & !3 | v >> 6);
            let near = (0_u8..).zip(&self.list);
            let near = near.min_by_key(|(_, known)| apart(**known, middle));
            self.near[place] = near.map_or(0, |(n, _)| n);
        }
        self.near[place]
    }

    fn off(&mut self, pixels: impl Iterator<Item = Color>) -> f32 {
        let (mut sum, mut count) = (0_u64, 0_u64);
        for color in pixels.step_by(5) {
            let near = self.nearest(color);
            sum += u64::from(apart(self.list[usize::from(near)], color));
            count += 1;
        }
        sum as f32 / count.max(1) as f32
    }

    fn dithered(&mut self, color: Color, x: usize, y: usize) -> u8 {
        const PATTERN: [[u8; 4]; 4] =
            [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
        let near = self.nearest(color);
        let first = self.list[usize::from(near)];
        if apart(first, color) < 20 {
            return near;
        }
        let beyond = [0, 1, 2].map(|n| {
            let (color, first) = (i32::from(color[n]), i32::from(first[n]));
            (2 * color - first).clamp(0, 255) as u8
        });
        let other = self.nearest(beyond);
        let second = self.list[usize::from(other)];
        let whole = apart(first, second) as f32;
        if whole == 0. {
            return near;
        }
        let along: i32 = (0..3)
            .map(|n| {
                let first = i32::from(first[n]);
                (i32::from(color[n]) - first) * (i32::from(second[n]) - first)
            })
            .sum();
        let share = along as f32 / whole;
        let pattern = (f32::from(PATTERN[y % 4][x % 4]) + 0.5) / 16.;
        if share > pattern { other } else { near }
    }
}

struct Tone {
    color: [f32; 3],
    weight: f32,
}

struct Group {
    tones: Vec<Tone>,
    mean: [f32; 3],
    axis: usize,
    spread: f32,
}

impl Group {
    fn new(tones: Vec<Tone>) -> Self {
        let whole: f32 = tones.iter().map(|tone| tone.weight).sum();
        let sum = |value: &dyn Fn(&Tone) -> f32| -> f32 {
            tones.iter().map(|tone| value(tone) * tone.weight).sum()
        };
        let mean = [0, 1, 2].map(|n| sum(&|tone| tone.color[n]) / whole.max(0.001));
        let spreads = [0, 1, 2].map(|n| sum(&|tone| (tone.color[n] - mean[n]).powi(2)));
        let axis = (0..3)
            .max_by(|a, b| spreads[*a].total_cmp(&spreads[*b]))
            .unwrap_or(0);
        Self {
            // One colour cannot be split.
            spread: if tones.len() > 1 { spreads[axis] } else { 0. },
            tones,
            mean,
            axis,
        }
    }
}

fn apart(a: Color, b: Color) -> u32 {
    let square = |n: usize| u32::from(a[n].abs_diff(b[n])).pow(2);
    square(0) + square(1) + square(2)
}
