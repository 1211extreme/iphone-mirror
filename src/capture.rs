use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::usb::{h264, session, wire::Format};
use crate::media::api::{Codec, CodecInfo};
use crate::media::source::{RecordStream, VideoSource};
use crate::media::stream::Record;

const GOP_CAP: usize = 240;
const GOP_BYTES: usize = 32 * 1024 * 1024;
const DECODE_QUEUE: usize = 8;
const WIFI_DECODE_QUEUE: usize = 48;
const DISPLAY: (u32, u32) = (3840, 2160);

static SHARED: Mutex<Inner> = Mutex::new(Inner::new());

enum Control {
    Usb(session::Control),
    Wifi(Option<tokio::sync::oneshot::Sender<()>>),
}

struct Inner {
    running: bool,
    control: Option<Control>,
    phase: &'static str,
    error: Option<String>,
    info: Option<CodecInfo>,
    format: Option<(u32, Vec<u8>)>,
    gop: Vec<Arc<Vec<u8>>>,
    gop_bytes: usize,
    key_in_gop: bool,
    tx: Option<SyncSender<Record>>,
    player: Option<crate::media::audio::Player>,
    next_audio_retry: Option<Instant>,
}

impl Inner {
    const fn new() -> Self {
        Self {
            running: false,
            control: None,
            phase: "idle",
            error: None,
            info: None,
            format: None,
            gop: Vec::new(),
            gop_bytes: 0,
            key_in_gop: false,
            tx: None,
            player: None,
            next_audio_retry: None,
        }
    }

    fn clear_gop(&mut self) {
        self.gop.clear();
        self.gop_bytes = 0;
        self.key_in_gop = false;
    }

    fn configure(&mut self, info: CodecInfo) {
        self.clear_gop();
        if let Some(tx) = &self.tx {
            if tx.try_send(Record::Config(info.clone())).is_err() {
                self.tx = None;
            }
        }
        self.info = Some(info);
    }
}

pub fn running() -> bool {
    SHARED.lock().unwrap().running
}

struct Feed;

impl session::Sink for Feed {
    fn state(&self, phase: &'static str, _detail: &str) {
        let mut g = SHARED.lock().unwrap();
        g.phase = if matches!(phase, "waiting" | "handshake") {
            "activating"
        } else {
            phase
        };
    }

    fn format(&self, f: &Format) {
        let mut g = SHARED.lock().unwrap();
        if g.format
            .as_ref()
            .is_some_and(|(c, cfg)| *c == f.codec && *cfg == f.config)
        {
            return;
        }
        g.format = Some((f.codec, f.config.clone()));
        let hevc = f.is_hevc();
        let info = CodecInfo {
            codec: if hevc { Codec::Hevc } else { Codec::H264 },
            description: if hevc {
                f.config.clone()
            } else {
                h264::rewrite_avcc(&f.config)
            },
            display: None,
        };
        log::info!(
            "usb direct: {} {}x{}",
            if hevc { "HEVC" } else { "H.264" },
            f.width,
            f.height
        );
        g.configure(info);
    }

    fn video(&self, au: Vec<u8>) {
        push_video(au, true);
    }

    fn audio(&self, pcm: &[u8]) {
        let mut g = SHARED.lock().unwrap();
        if g.phase != "streaming" {
            return;
        }
        if g.player.is_none() {
            let now = Instant::now();
            if g.next_audio_retry.is_some_and(|at| now < at) {
                return;
            }
            match crate::media::audio::Player::start() {
                Ok(player) => g.player = Some(player),
                Err(e) => {
                    g.next_audio_retry = Some(Instant::now() + Duration::from_secs(3));
                    log::warn!("usb direct: no sound output ({e}); picture only");
                    return;
                }
            }
        }
        g.player.as_mut().unwrap().feed(pcm);
    }
}

pub fn wifi_state(phase: &'static str) {
    let mut g = SHARED.lock().unwrap();
    g.phase = phase;
    if phase == "listening" {
        g.info = None;
        g.clear_gop();
        g.tx = None;
    }
}

pub fn wifi_format(info: CodecInfo) {
    let mut g = SHARED.lock().unwrap();
    if g.info.as_ref().is_some_and(|old| {
        old.codec == info.codec && old.description == info.description && old.display == info.display
    }) {
        return;
    }
    g.configure(info);
}

pub fn push_video(au: Vec<u8>, rewrite_avc: bool) {
    let mut g = SHARED.lock().unwrap();
    let hevc = match g.info.as_ref() {
        Some(i) => matches!(i.codec, Codec::Hevc),
        None => return,
    };
    let (mut data, key) = clean_access_unit(au, hevc);
    if data.is_empty() { return; }
    if !hevc && rewrite_avc {
        data = h264::rewrite_access_unit(&data).unwrap_or(data);
    }
    let data = Arc::new(data);
    if key {
        g.clear_gop();
        g.key_in_gop = true;
    }
    if g.key_in_gop {
        if g.gop.len() < GOP_CAP && data.len() <= GOP_BYTES - g.gop_bytes {
            g.gop_bytes += data.len();
            g.gop.push(data.clone());
        } else {
            g.clear_gop();
        }
    }
    if let Some(tx) = &g.tx {
        if tx.try_send(Record::Frame { key, data }).is_err() {
            g.tx = None;
            if rewrite_avc {
                g.clear_gop();
            }
        }
    }
}

pub fn status() -> (bool, &'static str, Option<String>) {
    let state = SHARED.lock().unwrap();
    (state.running, state.phase, state.error.clone())
}

pub fn clear_error() {
    let mut state = SHARED.lock().unwrap();
    if !state.running {
        state.error = None;
        state.phase = "idle";
    }
}

fn friendly(text: &str) -> String {
    let low = text.to_lowercase();
    if ["libusb0", "settings >"]
        .iter()
        .any(|k| low.contains(k))
    {
        text.into()
    } else if low.contains("trust was declined") {
        text.into()
    } else if low.contains("pair") || low.contains("trust") {
        "Unlock the device and tap Trust, then try again.".into()
    } else if ["not connected", "not found", "no device"]
        .iter()
        .any(|k| low.contains(k))
    {
        "The device was disconnected. Plug it back in and try again.".into()
    } else if ["in use", "busy", "access"].iter().any(|k| low.contains(k)) {
        "Another app is using the device's screen (Xcode, QuickTime, TikTok LIVE Studio). Close it and try again."
            .into()
    } else {
        text.into()
    }
}

pub fn start(serial: &str, pair_only: bool) {
    let mut g = SHARED.lock().unwrap();
    if g.running { return; }
    let retry_trust = g.error.as_deref().is_some_and(|error| {
        let text = error.to_ascii_lowercase();
        (text.contains("trust") || text.contains("unlock")) && !text.contains("was declined")
    });
    let (s, control) = session::Session::new(
        serial,
        Arc::new(Feed),
        DISPLAY,
        true,
        retry_trust,
    );
    *g = Inner::new();
    g.running = true;
    g.control = Some(Control::Usb(control.clone()));
    g.phase = if pair_only { "pairing" } else { "connecting" };
    drop(g);
    if let Err(error) = std::thread::Builder::new()
        .name("usbdirect".into())
        .spawn(move || {
            let r = if pair_only { s.pair() } else { s.run() };
            log::info!("usb direct: session ended ({r:?})");
            finish_usb(if control.stop.load(Relaxed) { Ok(()) } else { r });
        })
    {
        finish_usb(Err(error.to_string()));
    }
}

fn finish_usb(result: Result<(), String>) {
    let (phase, error) = result.err().map_or(("idle", None), |error| ("error", Some(friendly(&error))));
    let previous = std::mem::replace(&mut *SHARED.lock().unwrap(), Inner { phase, error, ..Inner::new() });
    drop(previous);
}

pub fn start_wifi(name: String) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    {
        let mut g = SHARED.lock().unwrap();
        if g.running { return; }
        *g = Inner {
            running: true,
            control: Some(Control::Wifi(Some(tx))),
            phase: "connecting",
            ..Inner::new()
        };
    }
    if let Err(error) = std::thread::Builder::new().name("airplay".into()).spawn(move || {
        finish_wifi(crate::wifi::run(rx, name));
    }) {
        finish_wifi(Err(error.to_string()));
    }
}

fn finish_wifi(result: Result<(), String>) {
    if let Err(error) = &result { log::warn!("airplay: {error}"); }
    let mut g = SHARED.lock().unwrap();
    *g = Inner { error: result.err(), ..Inner::new() };
}

pub fn stop() -> bool {
    {
        let mut g = SHARED.lock().unwrap();
        match &mut g.control {
            Some(Control::Usb(c)) => c.stop.store(true, Relaxed),
            Some(Control::Wifi(tx)) => {
                if let Some(tx) = tx.take() { let _ = tx.send(()); }
            }
            None => return false,
        }
    }
    let t = Instant::now();
    while running() && t.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(100));
    }
    true
}

pub struct CaptureSource;

impl VideoSource for CaptureSource {
    fn open(&mut self, stop: Arc<AtomicBool>) -> Option<(CodecInfo, Box<dyn RecordStream>)> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            {
                let mut g = SHARED.lock().unwrap();
                if stop.load(Relaxed) || !g.running {
                    return None;
                }
                if let Some(info) = g.info.clone().filter(|_| g.key_in_gop) {
                    let queue_capacity = if matches!(g.control, Some(Control::Wifi(_))) {
                        WIFI_DECODE_QUEUE
                    } else {
                        DECODE_QUEUE
                    };
                    let (tx, rx) = sync_channel(queue_capacity);
                    g.tx = Some(tx);
                    let pending = g
                        .gop
                        .iter()
                        .enumerate()
                        .map(|(i, d)| Record::Frame {
                            key: i == 0,
                            data: d.clone(),
                        })
                        .collect();
                    return Some((info, Box::new(CaptureRecords { pending, rx, stop })));
                }
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn finished(&self) -> bool {
        !running()
    }
}

struct CaptureRecords {
    pending: VecDeque<Record>,
    rx: Receiver<Record>,
    stop: Arc<AtomicBool>,
}

impl RecordStream for CaptureRecords {
    fn next_record(&mut self) -> Option<Record> {
        if self.stop.load(Relaxed) {
            return None;
        }
        if let Some(r) = self.pending.pop_front() {
            return Some(r);
        }
        loop {
            match self.rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => return Some(r),
                Err(RecvTimeoutError::Timeout) if !self.stop.load(Relaxed) && running() => continue,
                Err(_) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{clean_access_unit, friendly};

    #[test]
    fn removes_sei_in_place_without_losing_the_keyframe() {
        let aux = [0, 0, 0, 2, 6, 0];
        let key = [0, 0, 0, 2, 0x65, 0x80];
        let input = [aux, key, aux].concat();
        assert_eq!(clean_access_unit(input, false), (key.to_vec(), true));
    }

    #[test]
    fn errors_get_short_advice() {
        assert_eq!(
            friendly("InvalidHostID: pairing gone"),
            "Unlock the device and tap Trust, then try again."
        );
        assert!(friendly("usb: no device").starts_with("The device was disconnected"));
        assert!(friendly("resource busy").starts_with("Another app"));
        let own = "Install libusb0 first (Settings > Connection & Drivers).";
        assert_eq!(friendly(own), own);
        assert_eq!(friendly("odd"), "odd");
    }
}

fn clean_access_unit(mut au: Vec<u8>, hevc: bool) -> (Vec<u8>, bool) {
    let mut written = 0;
    let mut key = false;
    let mut i = 0;
    while i + 4 < au.len() {
        let n = u32::from_be_bytes(au[i..i + 4].try_into().unwrap()) as usize;
        let Some(nal) = au.get(i + 4..i + 4 + n).filter(|x| !x.is_empty()) else {
            break;
        };
        let start = i;
        i += 4 + n;
        let (sei, irap) = if hevc {
            let t = (nal[0] >> 1) & 0x3F;
            (t == 39 || t == 40, (16..=21).contains(&t))
        } else {
            let t = nal[0] & 0x1F;
            (t == 6, t == 5)
        };
        if sei {
            continue;
        }
        key |= irap;
        if start != written {
            au.copy_within(start..i, written);
        }
        written += i - start;
    }
    au.truncate(written);
    (au, key)
}
