use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::Result;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::buffer::{CHANNELS, RATE};
use super::{samples, Shared};

pub(crate) fn spawn(shared: Arc<Shared>) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("iphone-mirror-audio".into())
        .spawn(move || {
            if let Err(error) = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok() } {
                log::warn!("sound: COM initialization failed: {error}");
                return;
            }
            let mut failed = false;
            while !shared.stop.load(Relaxed) {
                match Stream::open() {
                    Ok(s) => {
                        failed = false;
                        log::info!(
                            "sound: WASAPI shared, buffer {} frames, output latency {:.1} ms",
                            s.size,
                            s.latency_ms
                        );
                        if let Err(e) = s.run(&shared) {
                            log::warn!("sound: output stopped: {e}");
                        }
                        shared.buf.lock().unwrap().clear();
                    }
                    Err(e) => {
                        if !failed {
                            log::warn!("sound: opening the output failed: {e}");
                        }
                        failed = true;
                    }
                }
                if !shared.stop.load(Relaxed) {
                    std::thread::park_timeout(Duration::from_millis(if failed { 1000 } else { 150 }));
                }
            }
            unsafe { CoUninitialize() };
        })
}

struct Stream {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    size: u32,
    latency_ms: f32,
}

impl Stream {
    fn open() -> Result<Self> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let wfx = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: CHANNELS as u16,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 4,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &wfx, None)?;
            let event = CreateEventW(None, false, false, None)?;
            let rest = (|| -> Result<_> {
                client.SetEventHandle(event)?;
                let size = client.GetBufferSize()?;
                let render: IAudioRenderClient = client.GetService()?;
                render.GetBuffer(size)?;
                render.ReleaseBuffer(size, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                client.Start()?;
                Ok((size, render))
            })();
            let (size, render) = match rest {
                Ok(v) => v,
                Err(e) => {
                    let _ = CloseHandle(event);
                    return Err(e);
                }
            };
            let stream_latency = client.GetStreamLatency().unwrap_or(0) as f32 / 10_000.0;
            let latency_ms = stream_latency + size as f32 * 1000.0 / RATE as f32;
            Ok(Self {
                client,
                render,
                event,
                size,
                latency_ms,
            })
        }
    }

    fn run(&self, shared: &Shared) -> Result<()> {
        while !shared.stop.load(Relaxed) {
            unsafe {
                if WaitForSingleObject(self.event, 200) != WAIT_OBJECT_0 {
                    continue;
                }
                let padding = self.client.GetCurrentPadding()?;
                let avail = self.size.saturating_sub(padding);
                if avail == 0 {
                    continue;
                }
                let p = self.render.GetBuffer(avail)?;
                let out = std::slice::from_raw_parts_mut(p as *mut i16, samples(avail as usize));
                shared.render(out);
                self.render.ReleaseBuffer(avail, 0)?;
            }
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}
