//! A tiny streaming linear resampler between interleaved stereo streams of different sample rates.
//! It keeps one source frame of lookahead, so it works block by block without allocation.

use rtrb::{Consumer, Producer};

use super::{CHANNELS, SAMPLE_RATE};

/// Resamples interleaved stereo frames from `source_rate` to [`SAMPLE_RATE`].
pub(crate) struct StereoResampler {
    /// Source frames per output frame.
    step: f64,
    /// Position between `prev` and `next`, in `0.0..1.0`.
    position: f64,
    prev: (f32, f32),
    next: (f32, f32),
    primed: bool,
}

impl StereoResampler {
    /// Resamples input at `source_rate` to [`SAMPLE_RATE`].
    pub fn new(source_rate: u32) -> Self {
        Self::with_step(f64::from(source_rate) / f64::from(SAMPLE_RATE))
    }

    /// Resamples the [`SAMPLE_RATE`] mix to an output device running at `output_rate`.
    pub fn for_output(output_rate: u32) -> Self {
        Self::with_step(f64::from(SAMPLE_RATE) / f64::from(output_rate.max(1)))
    }

    fn with_step(step: f64) -> Self {
        Self {
            step,
            position: 0.0,
            prev: (0.0, 0.0),
            next: (0.0, 0.0),
            primed: false,
        }
    }

    /// The next output frame. `pop` supplies source frames; an underrun counts as silence.
    pub fn next(&mut self, mut pop: impl FnMut() -> Option<(f32, f32)>) -> (f32, f32) {
        if !self.primed {
            self.prev = pop().unwrap_or((0.0, 0.0));
            self.next = pop().unwrap_or((0.0, 0.0));
            self.position = 0.0;
            self.primed = true;
        }
        let t = self.position as f32;
        let output = (
            self.prev.0 + (self.next.0 - self.prev.0) * t,
            self.prev.1 + (self.next.1 - self.prev.1) * t,
        );
        self.position += self.step;
        while self.position >= 1.0 {
            self.prev = self.next;
            self.next = pop().unwrap_or((0.0, 0.0));
            self.position -= 1.0;
        }
        output
    }

    /// Fills `out` (interleaved stereo) with resampled frames.
    pub fn fill(&mut self, out: &mut [f32], mut pop: impl FnMut() -> Option<(f32, f32)>) {
        for frame in out.as_chunks_mut::<2>().0 {
            let (left, right) = self.next(&mut pop);
            frame[0] = left;
            frame[1] = right;
        }
    }
}

/// Pops one interleaved stereo frame; `None` when the ring is empty. The two slots are read as
/// one chunk, so a concurrently pushed frame can never be split across channels.
pub(crate) fn pop_stereo(consumer: &mut Consumer<f32>) -> Option<(f32, f32)> {
    let chunk = consumer.read_chunk(CHANNELS).ok()?;
    let (first, second) = chunk.as_slices();
    let left = first[0];
    let right = if first.len() > 1 { first[1] } else { second[0] };
    chunk.commit_all();
    Some((left, right))
}

/// Copies captured frames into a ring as interleaved stereo (mono is duplicated, extra channels
/// are dropped). Both channels of a frame are committed in one chunk.
pub(crate) fn push_stereo(data: &[f32], channels: usize, producer: &mut Producer<f32>) {
    if channels == 0 {
        return;
    }
    for frame in data.chunks_exact(channels) {
        let (left, right) = match channels {
            1 => (frame[0], frame[0]),
            _ => (frame[0], frame[1]),
        };
        let Ok(mut chunk) = producer.write_chunk(CHANNELS) else {
            continue;
        };
        let (first, second) = chunk.as_mut_slices();
        first[0] = left;
        if first.len() > 1 {
            first[1] = right;
        } else {
            second[0] = right;
        }
        chunk.commit_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(samples: &[(f32, f32)]) -> impl FnMut() -> Option<(f32, f32)> {
        let mut samples = samples.iter().copied();
        move || samples.next()
    }

    #[test]
    fn same_rate_is_a_passthrough() {
        let source = [(1.0, -1.0), (2.0, -2.0), (3.0, -3.0)];
        let mut resampler = StereoResampler::new(SAMPLE_RATE);
        let mut pop = frames(&source);
        assert_eq!(resampler.next(&mut pop), (1.0, -1.0));
        assert_eq!(resampler.next(&mut pop), (2.0, -2.0));
        assert_eq!(resampler.next(&mut pop), (3.0, -3.0));
    }

    #[test]
    fn output_resampling_consumes_one_second_of_frames() {
        for rate in [44_100, 48_000, 96_000] {
            let mut resampler = StereoResampler::for_output(rate);
            let mut pops = 0_i64;
            for _ in 0..rate {
                resampler.next(|| {
                    pops += 1;
                    Some((pops as f32, 0.0))
                });
            }
            assert!(
                (pops - i64::from(SAMPLE_RATE) - 2).abs() <= 2,
                "{rate} Hz: {pops} source frames"
            );
        }
    }

    #[test]
    fn half_rate_interpolates_between_frames() {
        let source = [(0.0, 10.0), (2.0, 12.0), (4.0, 14.0)];
        let mut resampler = StereoResampler::new(SAMPLE_RATE / 2);
        let mut pop = frames(&source);
        assert_eq!(resampler.next(&mut pop), (0.0, 10.0));
        assert_eq!(resampler.next(&mut pop), (1.0, 11.0));
        assert_eq!(resampler.next(&mut pop), (2.0, 12.0));
        assert_eq!(resampler.next(&mut pop), (3.0, 13.0));
    }

    #[test]
    fn an_empty_source_is_silence() {
        let mut resampler = StereoResampler::new(SAMPLE_RATE);
        let mut pop = frames(&[]);
        assert_eq!(resampler.next(&mut pop), (0.0, 0.0));
        assert_eq!(resampler.next(&mut pop), (0.0, 0.0));
    }

    #[test]
    fn stereo_frames_stay_paired_across_ring_wraps() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::new(4);
        push_stereo(&[1.0, 2.0, 3.0, 4.0], 2, &mut producer);
        assert_eq!(pop_stereo(&mut consumer), Some((1.0, 2.0)));

        push_stereo(&[5.0, 6.0], 2, &mut producer);
        assert_eq!(pop_stereo(&mut consumer), Some((3.0, 4.0)));
        assert_eq!(pop_stereo(&mut consumer), Some((5.0, 6.0)));
        assert_eq!(pop_stereo(&mut consumer), None);
    }

    #[test]
    fn mono_frames_are_duplicated() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::new(4);
        push_stereo(&[0.5, 0.75], 1, &mut producer);
        assert_eq!(pop_stereo(&mut consumer), Some((0.5, 0.5)));
        assert_eq!(pop_stereo(&mut consumer), Some((0.75, 0.75)));
    }
}
