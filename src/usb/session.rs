use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::libusb0::{self, Config, Device, Open, TIMEOUT};
use super::mux::{UsbMux, LOCKDOWN_PORT};
use super::trust::{self, Purpose};
use super::wire::{self, CmTime, Format, Sample};

const VENDOR: u8 = 0xFF;
const QT_SUBCLASS: u8 = 0x2A;
const MUX_SUBCLASS: u8 = 0xFE;
const READ_SIZE: usize = 0x10000;
const READ_TIMEOUT_MS: u32 = 100;

pub trait Sink: Send + Sync {
    fn state(&self, phase: &'static str, detail: &str);
    fn format(&self, f: &Format);
    fn video(&self, au: Vec<u8>);
    fn audio(&self, pcm: &[u8]);
}

#[derive(Default)]
pub struct SkewMeter {
    scale: u32,
    last: Option<(f64, f64)>,
    first: Option<(f64, f64)>,
    win: Option<(f64, f64, f64)>,
    done: Option<(f64, f64)>,
}

impl SkewMeter {
    const WINDOW: f64 = 2.0;
    const MIN_SPAN: f64 = 6.0;
    const LIMIT: f64 = 0.002;
    const JUMP: f64 = 0.5;

    pub fn new() -> Self {
        Self {
            scale: 48000,
            ..Self::default()
        }
    }

    pub fn add(&mut self, pts: CmTime, local: CmTime) {
        if pts.scale != 0 {
            self.scale = pts.scale;
        }
        let (dev, loc) = (pts.seconds(), local.seconds());
        if let Some((ld, ll)) = self.last {
            let (dd, dl) = (dev - ld, loc - ll);
            if dd < 0.0 || dl < 0.0 || (dd - dl).abs() > Self::JUMP {
                *self = Self {
                    scale: self.scale,
                    ..Self::default()
                };
            }
        }
        self.last = Some((dev, loc));
        let off = loc - dev;
        match self.win {
            None => self.win = Some((dev, dev, off)),
            Some(w) if dev - w.0 >= Self::WINDOW => {
                if self.first.is_none() {
                    self.first = Some((w.1, w.2));
                } else {
                    self.done = Some((w.1, w.2));
                }
                self.win = Some((dev, dev, off));
            }
            Some(w) if off < w.2 => self.win = Some((w.0, dev, off)),
            _ => {}
        }
    }

    pub fn rate(&self) -> f64 {
        let nominal = if self.scale == 0 {
            48000.0
        } else {
            self.scale as f64
        };
        let (Some(f), Some(d)) = (self.first, self.done) else {
            return nominal;
        };
        let span = d.0 - f.0;
        if span < Self::MIN_SPAN {
            return nominal;
        }
        let r = nominal * (span + d.1 - f.1) / span;
        r.clamp(nominal * (1.0 - Self::LIMIT), nominal * (1.0 + Self::LIMIT))
    }
}

struct HostClock {
    id: u64,
    start: Instant,
}

impl HostClock {
    fn new(id: u64) -> Self {
        Self {
            id,
            start: Instant::now(),
        }
    }

    fn now(&self) -> CmTime {
        CmTime::ns(self.start.elapsed().as_nanos() as u64)
    }
}

const USB_CONFIGURATION_STALLED: &str = "The iPhone USB configuration is stalled.";

fn configure_capture(handle: &Open, config: u8) -> Result<(), String> {
    match handle.set_configuration(config) {
        Ok(()) => Ok(()),
        Err(_) if handle.active_configuration() == Some(config) => Ok(()),
        Err(-22) => Err(USB_CONFIGURATION_STALLED.into()),
        Err(error) => Err(format!("Could not switch the iPhone USB configuration ({error}).")),
    }
}

fn configs(dev: &Device) -> (Option<u8>, Option<u8>) {
    let has = |c: &Config, sub| {
        c.interfaces
            .iter()
            .any(|i| i.class == VENDOR && i.subclass == sub)
    };
    let qt = dev
        .configs
        .iter()
        .find(|c| has(c, QT_SUBCLASS))
        .map(|c| c.value);
    let mux = dev
        .configs
        .iter()
        .find(|c| !has(c, QT_SUBCLASS) && has(c, MUX_SUBCLASS))
        .map(|c| c.value);
    (mux, qt)
}

pub fn usb_attached(serial: &str, product_id: u16) -> Result<bool, String> {
    let Some(device) = libusb0::find(serial, product_id)? else { return Ok(false) };
    device.open().map(|_| true)
}

pub fn probe_name(serial: &str, product_id: u16) -> Option<String> {
    let dev = libusb0::find(serial, product_id).ok()??;
    let (normal, capture) = configs(&dev);
    if capture.is_some() { return None; }
    let normal = normal?;
    let handle = normal_handle(&dev, normal).ok()?;
    lockdown(&handle, &dev, normal, serial, Purpose::Name, Duration::from_millis(800)).ok().flatten()
}

fn normal_handle(dev: &Device, config: u8) -> Result<Arc<Open>, String> {
    let handle = Arc::new(dev.open()?);
    match handle.active_configuration() {
        Some(active) if active == config => return Ok(handle),
        Some(active) if active != 0 => return Err("Another app is using this iPhone.".into()),
        _ => {}
    }
    handle.set_configuration(config).map_err(|error| format!("Could not select the iPhone USB configuration ({error})."))?;
    Ok(handle)
}

fn mux_interface(dev: &Device, config: u8) -> Option<&libusb0::Iface> {
    dev.configs.iter().find(|c| c.value == config)?.interfaces.iter()
        .find(|i| i.class == VENDOR && i.subclass == MUX_SUBCLASS)
}

fn lockdown(
    handle: &Arc<Open>,
    dev: &Device,
    config: u8,
    serial: &str,
    purpose: Purpose<'_>,
    timeout: Duration,
) -> Result<Option<String>, String> {
    let iface = mux_interface(dev, config).ok_or("Missing iPhone USB pairing interface.")?;
    let (Some(ep_in), Some(ep_out)) = (iface.ep_in(), iface.ep_out()) else {
        return Err("Missing iPhone USB pairing endpoints.".into());
    };
    handle.claim(iface.number).map_err(|error| format!("Could not open the iPhone USB interface ({error})."))?;
    let result = UsbMux::start(handle.clone(), ep_in.address, ep_out.address, ep_out.max_packet, timeout)
        .and_then(|mux| trust::check(mux.connect(LOCKDOWN_PORT, timeout)?, serial, purpose));
    handle.release(iface.number);
    result
}

struct Capture {
    dev: Arc<Open>,
    iface: u8,
    ep_in: u8,
    ep_out: u8,
}

pub struct Session {
    serial: String,
    product_id: u16,
    sink: Arc<dyn Sink>,
    display: (u32, u32),
    stop: Arc<AtomicBool>,
    retry_trust: bool,
    audio_to_pc: Arc<AtomicBool>,
    mux_cfg: Option<u8>,
    cap: Option<Capture>,
    write_lock: Mutex<()>,
    need: Vec<u8>,
    clock: Option<HostClock>,
    audio_clock: Option<HostClock>,
    device_audio_clock: u64,
    skew: SkewMeter,
    pinged: bool,
    streaming: bool,
    audio_on: bool,
    released: bool,
}

#[derive(Clone)]
pub struct Control {
    pub stop: Arc<AtomicBool>,
    pub audio_to_pc: Arc<AtomicBool>,
}

impl Session {
    pub fn new(
        serial: &str,
        product_id: u16,
        sink: Arc<dyn Sink>,
        display: (u32, u32),
        audio_to_pc: bool,
        retry_trust: bool,
    ) -> (Self, Control) {
        let control = Control {
            stop: Arc::new(AtomicBool::new(false)),
            audio_to_pc: Arc::new(AtomicBool::new(audio_to_pc)),
        };
        let s = Self {
            serial: serial.replace('-', "").to_uppercase(),
            product_id,
            sink,
            display,
            stop: control.stop.clone(),
            retry_trust,
            audio_to_pc: control.audio_to_pc.clone(),
            mux_cfg: None,
            cap: None,
            write_lock: Mutex::new(()),
            need: Vec::new(),
            clock: None,
            audio_clock: None,
            device_audio_clock: 0,
            skew: SkewMeter::new(),
            pinged: false,
            streaming: false,
            audio_on: false,
            released: false,
        };
        (s, control)
    }

    pub fn run(mut self) -> Result<(), String> {
        let r = self.activate_with_recovery().and_then(|_| self.receive());
        self.close_stream();
        self.deactivate();
        if self.stop.load(Relaxed) {
            Ok(())
        } else {
            r
        }
    }

    pub fn pair(self) -> Result<(), String> {
        let mut dev = self.find()?.ok_or("The device is not connected.")?;
        if configs(&dev).1.is_some() {
            self.capture_request(&dev, false);
            dev = self.wait_reconnect(false, Duration::from_secs(6))?;
        }
        self.pair_in_normal(&dev)
    }

    fn pair_in_normal(&self, dev: &Device) -> Result<(), String> {
        self.sink.state("pairing", "Waiting for the iPhone trust prompt");
        let config = configs(dev).0.ok_or("Could not open the iPhone USB pairing interface. Reconnect the cable.")?;
        let handle = normal_handle(dev, config)?;
        let purpose = Purpose::Pair { stop: &self.stop, repair: self.retry_trust };
        lockdown(&handle, dev, config, &self.serial, purpose, Duration::from_secs(5))?;
        if self.stop.load(Relaxed) { return Err("Stopped.".into()); }
        Ok(())
    }

    fn find(&self) -> Result<Option<Device>, String> {
        libusb0::find(&self.serial, self.product_id)
    }

    fn capture_request(&self, dev: &Device, enable: bool) {
        if let Ok(h) = dev.open() {
            let _ = h.control(0x40, 0x52, 0, if enable { 2 } else { 0 }, &mut [], 1000);
        }
    }

    fn wait_reconnect(&self, want_capture: bool, patience: Duration) -> Result<Device, String> {
        let t = Instant::now();
        let mut saw_detach = false;
        while t.elapsed() < patience && !self.stop.load(Relaxed) {
            if let Some(device) = self.find()? {
                let capture = configs(&device).1.is_some();
                if capture == want_capture && device.open().is_ok() {
                    return Ok(device);
                }
                if !want_capture && !saw_detach && t.elapsed() >= Duration::from_millis(1800)
                    && device.open().is_ok()
                {
                    break;
                }
            } else {
                saw_detach = true;
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        if self.stop.load(Relaxed) {
            return Err("Stopped.".into());
        }
        Err(if want_capture {
            "The device did not come back in screen-capture mode. Restart the iPhone/iPad (turn it off and on), \
             plug it in again, unlock it and retry."
        } else {
            "The device did not leave screen-capture mode. Unplug it, plug it in again and retry."
        }
        .into())
    }

    fn activate_with_recovery(&mut self) -> Result<(), String> {
        match self.activate() {
            Err(error) if error == USB_CONFIGURATION_STALLED && !self.stop.load(Relaxed) => {
                self.sink.state("recovering-usb", "Refreshing the iPhone USB port");
                let dev = self.find()?.ok_or("The device was disconnected.")?;
                dev.open()?.cycle_port()?;
                log::info!("usb direct: cycled the USB port after a stalled configuration");
                let t = Instant::now();
                while !self.stop.load(Relaxed) && t.elapsed() < Duration::from_secs(6) {
                    if t.elapsed() >= Duration::from_millis(350) &&
                        self.find()?.is_some_and(|dev| dev.open().is_ok())
                    {
                        return self.activate();
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                Err(if self.stop.load(Relaxed) { "Stopped." } else { USB_CONFIGURATION_STALLED }.into())
            }
            result => result,
        }
    }

    fn activate(&mut self) -> Result<(), String> {
        let not_attached = "The iPhone Mirror driver is installed, but Windows hasn't attached it to the device yet. \
                            Unplug the cable and plug it in again (restart Windows if that doesn't help).";
        let mut dev = self.find()?.ok_or(not_attached)?;
        let (mux, mut qt) = configs(&dev);
        self.mux_cfg = mux;
        self.sink
            .state("activating", "Switching the device to screen capture");
        let mut adopt = false;
        if qt.is_some() {
            log::info!(
                "usb direct: device is still in capture mode; switching it back to normal first"
            );
            self.capture_request(&dev, false);
            match self.wait_reconnect(false, Duration::from_secs(6)) {
                Ok(d) => dev = d,
                Err(_) if !self.stop.load(Relaxed) => {
                    log::info!("usb direct: device stayed in capture mode; adopting it");
                    adopt = true;
                    dev = self
                        .find()?
                        .ok_or("The device disappeared. Plug it in again and retry.")?;
                }
                Err(e) => return Err(e),
            }
            let (m, q) = configs(&dev);
            self.mux_cfg = self.mux_cfg.or(m);
            qt = q;
        }
        let needs_trust = self.retry_trust || !trust::has_record(&self.serial);
        if !adopt {
            if needs_trust {
                self.pair_in_normal(&dev)?;
            }
            self.sink.state("activating", "Switching the device to screen capture");
            log::info!(
                "usb direct: requesting capture mode ({} configurations)",
                dev.configs.len()
            );
            self.capture_request(&dev, true);
            dev = self.wait_reconnect(true, Duration::from_secs(15))?;
            let (m, q) = configs(&dev);
            self.mux_cfg = self.mux_cfg.or(m);
            qt = q;
        }
        let qt = qt.ok_or(
            "The device did not offer its screen-capture configuration. Unlock it and try again. \
             If it keeps failing, restart the iPhone/iPad.",
        )?;
        log::info!(
            "usb direct: capture mode on ({} configurations, capture config {qt})",
            dev.configs.len()
        );

        {
            let h = Arc::new(dev.open()?);
            configure_capture(&h, qt)?;
            self.prove_trust(&h, &dev, qt, adopt && needs_trust)?;
        }

        let dev = self
            .find()?
            .ok_or("The device disappeared. Plug it in again and retry.")?;
        let h = Arc::new(dev.open()?);
        configure_capture(&h, qt)?;
        let cfg = dev
            .configs
            .iter()
            .find(|c| c.value == qt)
            .ok_or("capture configuration missing")?;
        let iface = cfg
            .interfaces
            .iter()
            .find(|i| i.class == VENDOR && i.subclass == QT_SUBCLASS)
            .ok_or("The capture interface is missing from the capture configuration.")?;
        h.claim(iface.number).map_err(|e| {
            format!(
                "Windows refused to open the capture interface ({e}). Unplug the device and retry."
            )
        })?;
        let (Some(ep_in), Some(ep_out)) = (iface.ep_in(), iface.ep_out()) else {
            return Err("The capture interface has no bulk endpoints.".into());
        };
        for ep in [ep_in.address, ep_out.address] {
            if let Err(e) = h.clear_halt(ep) {
                log::info!("usb direct: clear halt 0x{ep:02x}: {e}");
            }
        }
        log::info!(
            "usb direct: capture module started: config {qt}, interface {}, in=0x{:02x} out=0x{:02x}",
            iface.number,
            ep_in.address,
            ep_out.address
        );
        self.cap = Some(Capture {
            dev: h,
            iface: iface.number,
            ep_in: ep_in.address,
            ep_out: ep_out.address,
        });
        Ok(())
    }

    fn prove_trust(&self, h: &Arc<Open>, dev: &Device, qt: u8, pair: bool) -> Result<(), String> {
        if mux_interface(dev, qt).is_none() {
            log::warn!("usb direct: no usbmux interface in the capture configuration");
            return Ok(());
        }
        let purpose = if pair {
            self.sink.state("pairing", "Waiting for the iPhone trust prompt");
            Purpose::Pair { stop: &self.stop, repair: self.retry_trust }
        } else {
            self.sink.state("activating", "Checking that this PC is trusted");
            Purpose::Verify
        };
        let result = lockdown(h, dev, qt, &self.serial, purpose, Duration::from_secs(5));
        match result {
            Ok(_) => {
                log::info!("usb direct: trust confirmed (lockdown session started and stopped)");
                Ok(())
            }
            Err(e) => {
                log::warn!("usb direct: lockdown session failed: {e}");
                if pair || e == super::pair::TRUST_REQUIRED {
                    Err(e)
                } else if ["PasswordProtected", "DeviceLocked", "InvalidHostID", "Pair"].iter().any(|code| e.contains(code)) {
                    Err(super::pair::TRUST_REQUIRED.into())
                } else {
                    Ok(())
                }
            }
        }
    }

    fn deactivate(&mut self) {
        let Some(c) = self.cap.take() else {
            if let Ok(Some(d)) = self.find() {
                if configs(&d).1.is_some() {
                    self.capture_request(&d, false);
                    log::info!("usb direct: capture mode undone after a failed start");
                }
            }
            return;
        };
        c.dev.release(c.iface);
        let _ = c.dev.control(0x40, 0x52, 0, 0, &mut [], 1000);
        if let Some(cfg) = self.mux_cfg {
            let _ = c.dev.set_configuration(cfg);
        }
        log::info!("usb direct: device restored to its normal configuration");
    }

    fn release_capture(&mut self) {
        if let Some(c) = self.cap.take() {
            c.dev.release(c.iface);
        }
    }

    fn write(&self, data: &[u8]) -> Result<(), String> {
        self.write_timeout(data, 2000)
            .map_err(|e| format!("USB connection lost: {e}"))
    }

    fn write_timeout(&self, data: &[u8], timeout: u32) -> Result<(), i32> {
        let c = self.cap.as_ref().ok_or(-1)?;
        let _g = self.write_lock.lock().unwrap();
        c.dev.write(c.ep_out, data, timeout).map(drop)
    }

    fn start_reader(&self) -> (Receiver<Result<Vec<u8>, i32>>, Arc<AtomicBool>) {
        let c = self.cap.as_ref().unwrap();
        let (dev, ep) = (c.dev.clone(), c.ep_in);
        let (tx, rx) = sync_channel(4096);
        let on = Arc::new(AtomicBool::new(true));
        let (on2, stop) = (on.clone(), self.stop.clone());
        std::thread::Builder::new()
            .name("usbdirect-read".into())
            .spawn(move || {
                let mut buf = vec![0u8; READ_SIZE];
                while on2.load(Relaxed) && !stop.load(Relaxed) {
                    match dev.read(ep, &mut buf, READ_TIMEOUT_MS) {
                        Ok(n) => {
                            if tx.send(Ok(buf[..n].to_vec())).is_err() {
                                return;
                            }
                        }
                        Err(TIMEOUT) => {
                            let _ = tx.try_send(Err(TIMEOUT));
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            return;
                        }
                    }
                }
            })
            .expect("reader thread");
        (rx, on)
    }

    fn receive(&mut self) -> Result<(), String> {
        self.sink
            .state("waiting", "Unlock the device and keep it unlocked");
        let mut buf: Vec<u8> = Vec::new();
        let mut received = 0usize;
        let mut silent = Instant::now();
        let mut retried = false;
        let (opened, mut seen_frame) = (Instant::now(), false);
        let mut prompted_to_unlock = false;
        let (mut rx, mut reading) = self.start_reader();
        let (mut stats_at, mut stats_bytes, mut frames) = (Instant::now(), 0usize, 0u32);
        let result = loop {
            if self.stop.load(Relaxed) {
                break Ok(());
            }
            let item = match rx.recv_timeout(Duration::from_millis(500)) {
                Ok(i) => i,
                Err(RecvTimeoutError::Timeout) => Err(TIMEOUT),
                Err(RecvTimeoutError::Disconnected) => Err(-1),
            };
            if received > 0 && stats_at.elapsed() >= Duration::from_secs(5) {
                let secs = stats_at.elapsed().as_secs_f64();
                log::info!(
                    "usb direct: {:.1} fps, {:.1} Mbps, audio skew {:.1} Hz",
                    frames as f64 / secs,
                    (received - stats_bytes) as f64 * 8.0 / secs / 1e6,
                    self.skew.rate()
                );
                (stats_at, stats_bytes, frames) = (Instant::now(), received, 0);
            }
            if !seen_frame && opened.elapsed() > Duration::from_secs(60) {
                break Err(super::pair::TRUST_REQUIRED.into());
            }
            if !seen_frame && !prompted_to_unlock && received > 0 && opened.elapsed() >= Duration::from_secs(2) {
                prompted_to_unlock = true;
                self.sink.state("waiting-unlock", "Waiting for the first picture");
            }
            let chunk = match item {
                Ok(c) => c,
                Err(TIMEOUT) => {
                    if received == 0 && !retried && silent.elapsed() > Duration::from_secs(4) {
                        retried = true;
                        log::info!("usb direct: no data; switching capture mode off and on once");
                        reading.store(false, Relaxed);
                        self.release_capture();
                        if let Err(e) = self.activate() {
                            break Err(e);
                        }
                        self.sink
                            .state("waiting", "Unlock the device and keep it unlocked");
                        self.pinged = false;
                        silent = Instant::now();
                        (rx, reading) = self.start_reader();
                        continue;
                    }
                    if received == 0 && retried && silent.elapsed() > Duration::from_secs(10) {
                        break Err("The device opened screen capture but sent nothing. Restart the iPhone/iPad \
                                   (turn it off and on), unlock it, keep it on the home screen, then press Start \
                                   casting again."
                            .into());
                    }
                    if !self.pinged {
                        let ok = self.write_timeout(&wire::ping(true), 100).is_ok();
                        self.pinged = true;
                        log::info!(
                            "usb direct: active PING {}",
                            if ok { "sent" } else { "not taken" }
                        );
                    }
                    continue;
                }
                Err(e) => break Err(format!("USB connection lost: {e}")),
            };
            if received == 0 {
                log::info!("usb direct: first {} bytes from the device", chunk.len());
            }
            received += chunk.len();
            buf.extend_from_slice(&chunk);
            let mut start = 0;
            let mut failed = None;
            while buf.len() - start >= 8 {
                let len = wire::u32_at(&buf, start).unwrap() as usize;
                if !(8..=64 << 20).contains(&len) {
                    failed = Some(format!("Corrupt packet length {len} from the device."));
                    break;
                }
                if buf.len() - start < len {
                    break;
                }
                let packet = buf[start + 4..start + len].to_vec();
                start += len;
                match self.handle(&packet) {
                    Ok(true) => {
                        frames += 1;
                        seen_frame = true;
                    }
                    Ok(false) => {}
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            buf.drain(..start);
            if let Some(e) = failed {
                break Err(e);
            }
        };
        reading.store(false, Relaxed);
        result
    }

    fn apply_audio_route(&mut self) {
        let on = self.audio_to_pc.load(Relaxed);
        if self.audio_clock.is_none() || on == self.audio_on {
            return;
        }
        let packet = if on {
            wire::hpa1(self.device_audio_clock)
        } else {
            wire::asyn(wire::HPA0, self.device_audio_clock, &[])
        };
        match self.write(&packet) {
            Ok(()) => {
                self.audio_on = on;
                log::info!(
                    "usb direct: sound {}",
                    if on {
                        "to this PC"
                    } else {
                        "back on the device"
                    }
                );
            }
            Err(e) => log::info!("usb direct: could not move the sound: {e}"),
        }
    }

    fn close_stream(&mut self) {
        if self.cap.is_none() {
            return;
        }
        let _ = self.write_timeout(&wire::asyn(wire::HPA0, self.device_audio_clock, &[]), 1000);
        let _ = self.write_timeout(&wire::asyn(wire::HPD0, wire::EMPTY_CF, &[]), 1000);
        if !self.released {
            let c = self.cap.as_ref().unwrap();
            let mut b = vec![0u8; READ_SIZE];
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(1) {
                match c.dev.read(c.ep_in, &mut b, 100) {
                    Ok(n) if b[..n].windows(4).any(|w| w == wire::RELS.to_le_bytes()) => break,
                    Ok(_) | Err(TIMEOUT) => {}
                    Err(_) => break,
                }
            }
        }
        let _ = self.write_timeout(&wire::asyn(wire::HPD0, wire::EMPTY_CF, &[]), 1000);
    }

    fn handle(&mut self, p: &[u8]) -> Result<bool, String> {
        self.apply_audio_route();
        match wire::u32_at(p, 0) {
            Some(wire::PING) => {
                if !self.pinged {
                    self.write(&wire::ping(false))?;
                    self.pinged = true;
                }
                self.sink
                    .state("handshake", "Device answered, setting up the stream");
                Ok(false)
            }
            Some(wire::SYNC) => self.handle_sync(p).map(|_| false),
            Some(wire::ASYN) => self.handle_asyn(p),
            _ => Ok(false),
        }
    }

    fn handle_sync(&mut self, p: &[u8]) -> Result<(), String> {
        let (Some(sub), Some(corr)) = (wire::u32_at(p, 12), wire::u64_at(p, 16)) else {
            return Ok(());
        };
        let body_u64 = wire::u64_at(p, 24).unwrap_or(0);
        match sub {
            wire::CWPA => {
                self.device_audio_clock = body_u64;
                let clock = HostClock::new(body_u64 + 1000);
                self.skew = SkewMeter::new();
                let (w, h) = self.display;
                self.write(&wire::hpd1(w, h))?;
                self.write(&wire::hpd1(w, h))?;
                self.write(&wire::reply_clock(corr, clock.id))?;
                self.audio_clock = Some(clock);
                self.write(&wire::hpa1(body_u64))?;
                self.audio_on = true;
            }
            wire::CVRP => {
                self.need = wire::asyn(wire::NEED, body_u64, &[]);
                self.write(&self.need.clone())?;
                self.write(&wire::reply_clock(corr, body_u64 + 0x1000AF))?;
            }
            wire::CLOK => {
                let clock_ref = wire::u64_at(p, 4).unwrap_or(0) + 0x10000;
                self.clock = Some(HostClock::new(clock_ref));
                self.write(&wire::reply_clock(corr, clock_ref))?;
            }
            wire::TIME => {
                let t = self.clock.as_ref().map(HostClock::now).unwrap_or_default();
                self.write(&wire::reply_time(corr, t))?;
            }
            wire::AFMT => self.write(&wire::reply_dict(corr, &[("Error", wire::Value::U32(0))]))?,
            wire::SKEW => self.write(&wire::reply_skew(corr, self.skew.rate()))?,
            wire::OG | wire::STOP => self.write(&wire::reply_empty(corr))?,
            _ => {}
        }
        Ok(())
    }

    fn handle_asyn(&mut self, p: &[u8]) -> Result<bool, String> {
        match wire::u32_at(p, 12) {
            Some(wire::FEED) => {
                if !self.need.is_empty() {
                    self.write(&self.need.clone())?;
                }
                let Some(s) = p.get(16..).and_then(Sample::parse) else {
                    return Ok(false);
                };
                if let Some(f) = s.format.as_ref().filter(|f| !f.config.is_empty()) {
                    self.sink.format(f);
                }
                if s.data.is_empty() {
                    return Ok(false);
                }
                self.sink.video(s.data);
                if !self.streaming {
                    self.streaming = true;
                    self.sink.state("streaming", "");
                }
                Ok(true)
            }
            Some(wire::EAT) => {
                let Some(s) = p.get(16..).and_then(Sample::parse) else {
                    return Ok(false);
                };
                if let Some(c) = &self.audio_clock {
                    self.skew.add(s.pts, c.now());
                }
                let fmt = s.format.as_ref().filter(|f| f.sound);
                if fmt.is_none_or(|f| f.channels == 2 && f.bits == 16) {
                    self.sink.audio(&s.data);
                }
                Ok(false)
            }
            Some(wire::RELS) => {
                self.released = true;
                Ok(false)
            }
            _ => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(m: &mut SkewMeter, seconds: f64, rate: f64, jitter: f64, start: (f64, f64)) {
        let mut t = 0.0;
        let mut k = 0u32;
        while t < seconds {
            k = k.wrapping_mul(1103515245).wrapping_add(12345);
            let j = jitter * ((k >> 16) & 0x7FFF) as f64 / 32768.0;
            let dev = start.0 + t;
            let loc = start.1 + t * rate + 0.02 + j;
            m.add(
                CmTime {
                    value: (dev * 48000.0) as u64,
                    scale: 48000,
                    flags: 0,
                    epoch: 0,
                },
                CmTime::ns((loc * 1e9) as u64),
            );
            t += 0.02;
        }
    }

    #[test]
    fn skew_meter() {
        let mut m = SkewMeter::new();
        assert_eq!(m.rate(), 48000.0);
        feed(&mut m, 30.0, 1.0, 0.03, (0.0, 0.0));
        assert!((m.rate() - 48000.0).abs() < 24.0, "{}", m.rate());

        let mut m = SkewMeter::new();
        feed(&mut m, 60.0, 1.0005, 0.01, (0.0, 0.0));
        assert!((m.rate() - 48024.0).abs() < 6.0, "{}", m.rate());

        let mut m = SkewMeter::new();
        feed(&mut m, 20.0, 1.0, 0.0, (0.0, 0.0));
        feed(&mut m, 20.0, 1.0, 0.0, (3.0, 25.0));
        assert!((m.rate() - 48000.0).abs() < 24.0, "{}", m.rate());
    }
}
