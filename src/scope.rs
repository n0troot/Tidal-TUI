//! Spectrum analyser for the visualiser.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use realfft::{RealFftPlanner, RealToComplex};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

const SIZE: usize = 2048;

/// Listens to what this PC is playing. Samples stay in a small in-memory buffer and are never stored.
pub struct Listener {
    _stream: cpal::Stream,
    samples: Arc<Mutex<VecDeque<f32>>>,
    pub rate: u32,
}

impl Listener {
    pub fn start() -> Option<Self> {
        // Opening an output device for input is how Windows exposes "what you hear".
        let device = cpal::default_host().default_output_device()?;
        let config = device.default_output_config().ok()?.config();
        let samples = Arc::new(Mutex::new(VecDeque::with_capacity(SIZE)));
        let (sink, channels) = (samples.clone(), config.channels.max(1) as usize);
        let stream = device
            .build_input_stream(
                config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    let Ok(mut s) = sink.try_lock() else { return };
                    for frame in data.chunks_exact(channels) {
                        if s.len() >= SIZE {
                            s.pop_front();
                        }
                        s.push_back(frame.iter().take(2).sum::<f32>() / channels.min(2) as f32);
                    }
                },
                |_| {},
                None,
            )
            .ok()?;
        stream.play().ok()?;
        Some(Self { _stream: stream, samples, rate: config.sample_rate })
    }

    pub fn samples(&self) -> Vec<f32> {
        self.samples.lock().unwrap().iter().copied().collect()
    }
}

#[derive(Default)]
pub struct Spectrum {
    pub bars: Vec<f32>,
    /// The highest recent point of each bar, sinking slowly.
    pub peaks: Vec<f32>,
    /// Loudest recent level, so quiet and loud music both fill the display.
    reference: f32,
    /// Working this out takes longer than using it.
    fft: Option<Arc<dyn RealToComplex<f32>>>,
}

impl Spectrum {
    /// Updates `count` bars (0 to 1) from the latest samples. Bars jump up and fall smoothly.
    pub fn update(&mut self, samples: &[f32], rate: u32, count: usize) {
        self.bars.resize(count, 0.0);
        self.peaks.resize(count, 0.0);
        let mut levels = vec![0.0f32; count];
        if samples.len() >= SIZE && rate > 0 {
            let fft = self.fft.get_or_insert_with(|| RealFftPlanner::<f32>::new().plan_fft_forward(SIZE)).clone();
            let mut input: Vec<f32> = samples[samples.len() - SIZE..]
                .iter()
                .enumerate()
                .map(|(i, s)| s * (0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / SIZE as f32).cos()))
                .collect();
            let mut output = fft.make_output_vec();
            if fft.process(&mut input, &mut output).is_ok() {
                let (low, high) = (45.0f32, 14_000.0f32.min(rate as f32 / 2.0));
                let edge = |i: usize| low * (high / low).powf(i as f32 / count as f32) * SIZE as f32 / rate as f32;
                for (i, level) in levels.iter_mut().enumerate() {
                    let from = (edge(i) as usize).clamp(1, output.len() - 1);
                    let to = (edge(i + 1).ceil() as usize).clamp(from + 1, output.len());
                    let peak = output[from..to].iter().map(|c| c.norm()).fold(0.0, f32::max);
                    // Music has far less energy up high; lift it so the whole width moves.
                    *level = peak * (1.0 + 5.0 * i as f32 / count as f32) / SIZE as f32;
                }
            }
        }
        let loudest = levels.iter().copied().fold(0.0, f32::max);
        self.reference = loudest.max(self.reference * 0.995).max(0.001);
        for (bar, level) in self.bars.iter_mut().zip(levels) {
            let target = (level / self.reference).sqrt().min(1.0);
            *bar = if target > *bar { *bar + (target - *bar) * 0.6 } else { (*bar - 0.045).max(target) };
        }
        for (peak, bar) in self.peaks.iter_mut().zip(&self.bars) {
            *peak = (*peak - 0.014).max(*bar);
        }
    }

    /// How strong the bass is right now, 0 to 1.
    pub fn bass(&self) -> f32 {
        let n = (self.bars.len() / 7).max(1);
        let level = self.bars.iter().take(n).sum::<f32>() / n as f32;
        ((level - 0.45) / 0.5).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pure_tone_peaks_in_one_place_and_silence_fades() {
        let tone: Vec<f32> = (0..SIZE).map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / 48000.0).sin()).collect();
        let mut s = Spectrum::default();
        (0..10).for_each(|_| s.update(&tone, 48000, 32));
        let peak = s.bars.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        let expected = ((1000f32 / 45.0).ln() / (14000f32 / 45.0).ln() * 32.0) as usize;
        assert!(peak.abs_diff(expected) <= 1, "peak {peak}, expected {expected}");
        assert!(s.bars[2] < 0.3 && s.bars[30] < 0.3);
        (0..40).for_each(|_| s.update(&[0.0; SIZE], 48000, 32));
        assert!(s.bars.iter().all(|b| *b < 0.01));
    }
}
