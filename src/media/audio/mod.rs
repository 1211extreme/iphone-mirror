pub mod buffer;
#[cfg(windows)]
mod wasapi;

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

use buffer::{frames_ms, JitterBuffer, CHANNELS};

pub(crate) struct Shared {
    pub buf: Mutex<JitterBuffer>,
    pub stop: AtomicBool,
}

impl Shared {
    pub fn render(&self, out: &mut [i16]) {
        let played = self.buf.lock().unwrap().pull(out, Instant::now());
        let (volume, muted) = crate::audio_level();
        if !played || muted || volume <= 0.0 {
            out.fill(0);
        } else if volume < 0.999 {
            for s in out.iter_mut() {
                *s = (*s as f32 * volume) as i16;
            }
        }
    }
}

pub struct Player {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    samples: Vec<i16>,
    report_at: Instant,
    reported: (u64, u64),
}

impl Player {
    pub fn start() -> std::io::Result<Self> {
        Self::with_jitter(0.0)
    }

    pub fn with_jitter(jitter_ms: f32) -> std::io::Result<Self> {
        let mut buffer = JitterBuffer::default();
        buffer.set_smooth(true);
        buffer.set_jitter_ms(jitter_ms);
        let shared = Arc::new(Shared {
            buf: Mutex::new(buffer),
            stop: AtomicBool::new(false),
        });
        let thread = wasapi::spawn(shared.clone())?;
        Ok(Self {
            shared,
            thread: Some(thread),
            samples: Vec::new(),
            report_at: Instant::now(),
            reported: (0, 0),
        })
    }

    pub fn feed(&mut self, pcm: &[u8]) {
        self.samples.clear();
        self.samples.extend(pcm
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]])));
        let mut b = self.shared.buf.lock().unwrap();
        b.feed(&self.samples);
        if self.report_at.elapsed().as_secs_f32() >= 5.0 {
            let gaps = b.underruns - self.reported.0;
            let dropped = frames_ms(b.dropped_frames - self.reported.1);
            if gaps > 0 || dropped >= 1.0 {
                log::info!(
                    "sound: {gaps} gaps, {dropped:.0} ms dropped in {:.0} s; margin {:.1} ms, output block {:.1} ms, queued {:.0} ms",
                    self.report_at.elapsed().as_secs_f32(),
                    frames_ms(b.margin as u64),
                    frames_ms(b.block as u64),
                    frames_ms(b.queued_frames() as u64)
                );
            }
            self.reported = (b.underruns, b.dropped_frames);
            self.report_at = Instant::now();
        }
    }

}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

pub(crate) fn samples(frames: usize) -> usize {
    frames * CHANNELS
}
