use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindowVisible};

use crate::media::d3d::{Gpu, Ring, SharedRing};
use crate::media::stats::Stats;

struct Shared {
    gpu: Arc<Gpu>,
    ring: SharedRing,
    stats: Arc<Stats>,
    decoder_gate: Mutex<()>,
    closing: AtomicBool,
    _foundation: crate::media::decoder::MediaFoundation,
}

pub struct View {
    shared: Arc<Shared>,
    render: Option<JoinHandle<()>>,
    decode: Option<(Arc<AtomicBool>, JoinHandle<()>)>,
}

impl View {
    pub fn new(hwnd: HWND) -> Result<Self> {
        let foundation = crate::media::decoder::MediaFoundation::start()?;
        let shared = Arc::new(Shared {
            gpu: Arc::new(Gpu::create()?),
            ring: Arc::new(Mutex::new(Ring::default())),
            stats: Arc::new(Stats::default()),
            decoder_gate: Mutex::new(()),
            closing: AtomicBool::new(false),
            _foundation: foundation,
        });
        let inner = shared.clone();
        let hwnd = hwnd.0 as isize;
        let render = thread::Builder::new().name("iphone-mirror-render".into()).spawn(move || {
            while !inner.closing.load(Relaxed) {
                match render(&inner, HWND(hwnd as _)) {
                    Ok(()) => break,
                    Err(error) => {
                        log::warn!("Renderer: {error}");
                        thread::sleep(Duration::from_millis(200));
                    }
                }
            }
        }).map_err(|error| windows::core::Error::new(windows::Win32::Foundation::E_FAIL, error.to_string()))?;
        Ok(Self {
            shared,
            render: Some(render),
            decode: None,
        })
    }

    pub fn start(&mut self) {
        self.stop();
        let shared = self.shared.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let signal = stop.clone();
        if let Ok(worker) = thread::Builder::new().name("iphone-mirror-decode".into()).spawn(move || {
            let _decoder = shared.decoder_gate.lock().unwrap();
            if signal.load(Relaxed) { return; }
            crate::media::decoder::run(
                shared.gpu.clone(), shared.ring.clone(), shared.stats.clone(), signal,
                Box::new(crate::capture::CaptureSource),
            );
        }) {
            self.decode = Some((stop, worker));
        }
    }

    pub fn stop(&mut self) {
        if let Some((stop, _worker)) = self.decode.take() {
            stop.store(true, Relaxed);
        }
        let mut ring = self.shared.ring.lock().unwrap();
        ring.clear();
        ring.arrived.notify_all();
        self.shared.stats.width.store(0, Relaxed);
        self.shared.stats.height.store(0, Relaxed);
    }

    pub fn size(&self) -> (u32, u32) {
        (self.shared.stats.width.load(Relaxed), self.shared.stats.height.load(Relaxed))
    }

}

impl Drop for View {
    fn drop(&mut self) {
        self.stop();
        self.shared.closing.store(true, Relaxed);
        self.shared.ring.lock().unwrap().arrived.notify_all();
        if let Some(render) = self.render.take() {
            let _ = render.join();
        }
    }
}

fn render(shared: &Shared, hwnd: HWND) -> Result<()> {
    unsafe {
        let gpu = &shared.gpu;
        let factory: IDXGIFactory2 = CreateDXGIFactory1()?;
        let mut size = (16, 16);
        let flags = DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags.0 as u32,
            ..Default::default()
        };
        let swap: IDXGISwapChain2 = factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None)?.cast()?;
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
        swap.SetMaximumFrameLatency(1)?;
        let waitable = swap.GetFrameLatencyWaitableObject();
        struct WaitHandle(windows::Win32::Foundation::HANDLE);
        impl Drop for WaitHandle {
            fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
        }
        let waitable = WaitHandle(waitable);
        let mut processor: Option<Processor> = None;
        let mut last: Option<u64> = None;
        while !shared.closing.load(Relaxed) {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            let mut bounds = RECT::default();
            GetClientRect(hwnd, &mut bounds)?;
            if bounds.right <= 0 || bounds.bottom <= 0 {
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            let wanted = (bounds.right as u32, bounds.bottom as u32);
            if wanted != size {
                processor = None;
                swap.ResizeBuffers(0, wanted.0, wanted.1, DXGI_FORMAT_UNKNOWN, flags)?;
                size = wanted;
                last = None;
            }
            {
                let mut ring = shared.ring.lock().unwrap();
                if ring.queue.is_empty() && Some(sequence(&ring)) == last {
                    let arrived = ring.arrived.clone();
                    ring = arrived.wait_timeout(ring, Duration::from_millis(50)).unwrap().0;
                }
                if ring.queue.is_empty() && Some(sequence(&ring)) == last {
                    continue;
                }
            }
            let _ = WaitForSingleObject(waitable.0, 50);
            let (frame, sequence) = {
                let mut ring = shared.ring.lock().unwrap();
                while ring.queue.len() > 1 && ring.queue.front().is_some_and(|slot| {
                    ring.meta[*slot].1.is_some_and(|at| at.elapsed() > Duration::from_millis(45))
                }) {
                    ring.queue.pop_front();
                }
                let (slot, _) = ring.next();
                let frame = slot.and_then(|slot| ring.slots[slot].as_ref())
                    .map(|slot| (slot.tex.clone(), slot.w, slot.h, slot.src));
                (frame, sequence(&ring))
            };
            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            if let Some((texture, width, height, source)) = frame {
                if processor.as_ref().is_none_or(|p| p.size != (width, height, size)) {
                    processor = Some(Processor::new(gpu, width, height, size)?);
                }
                processor.as_ref().unwrap().draw(gpu, &texture, &back, source, bounds)?;
            } else {
                let mut target = None;
                gpu.device.CreateRenderTargetView(&back, None, Some(&mut target))?;
                gpu.context.ClearRenderTargetView(target.as_ref().unwrap(), &[0.0, 0.0, 0.0, 1.0]);
            }
            drop(back);
            swap.Present(1, DXGI_PRESENT(0)).ok()?;
            last = Some(sequence);
        }
        Ok(())
    }
}

fn sequence(ring: &Ring) -> u64 {
    ring.showing.map_or(0, |slot| ring.meta[slot].0)
}

struct Processor {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    size: (u32, u32, (u32, u32)),
}

impl Processor {
    unsafe fn new(gpu: &Gpu, width: u32, height: u32, output: (u32, u32)) -> Result<Self> {
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: rate,
            OutputWidth: output.0,
            OutputHeight: output.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = gpu.video_device.CreateVideoProcessorEnumerator(&desc)?;
        let processor = gpu.video_device.CreateVideoProcessor(&enumerator, 0)?;
        let context = &gpu.video_context;
        context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
        context.VideoProcessorSetStreamColorSpace(&processor, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0x14 });
        context.VideoProcessorSetOutputColorSpace(&processor, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
        let black = D3D11_VIDEO_COLOR {
            Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } }
        };
        context.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
        Ok(Self { enumerator, processor, size: (width, height, output) })
    }

    unsafe fn draw(&self, gpu: &Gpu, picture: &ID3D11Texture2D, back: &ID3D11Texture2D, source: RECT, bounds: RECT) -> Result<()> {
        let (width, height) = fit((source.right - source.left, source.bottom - source.top), (bounds.right, bounds.bottom), true);
        let left = (bounds.right - width) / 2;
        let top = (bounds.bottom - height) / 2;
        let destination = RECT { left, top, right: left + width, bottom: top + height };
        let context = &gpu.video_context;
        context.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&source));
        context.VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&destination));
        context.VideoProcessorSetOutputTargetRect(&self.processor, true, Some(&bounds));
        let mut input = None;
        gpu.video_device.CreateVideoProcessorInputView(
            picture, &self.enumerator, &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            }, Some(&mut input),
        )?;
        let mut output = None;
        gpu.video_device.CreateVideoProcessorOutputView(
            back, &self.enumerator, &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            }, Some(&mut output),
        )?;
        let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(input),
            ..Default::default()
        }];
        let result = context.VideoProcessorBlt(&self.processor, output.as_ref().unwrap(), 0, &streams);
        ManuallyDrop::drop(&mut streams[0].pInputSurface);
        result
    }
}

pub fn fit(source: (i32, i32), bounds: (i32, i32), upscale: bool) -> (i32, i32) {
    let scale = (f64::from(bounds.0) / f64::from(source.0))
        .min(f64::from(bounds.1) / f64::from(source.1))
        .min(if upscale { f64::INFINITY } else { 1.0 });
    ((f64::from(source.0) * scale).round().max(1.0) as i32,
     (f64::from(source.1) * scale).round().max(1.0) as i32)
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn fits_portrait_and_landscape_without_enlarging_the_source() {
        assert_eq!(fit((1170, 2532), (1920, 1040), false), (481, 1040));
        assert_eq!(fit((2532, 1170), (1920, 1040), false), (1920, 887));
        assert_eq!(fit((1170, 2532), (3840, 2760), false), (1170, 2532));
    }
}
