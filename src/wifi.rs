use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Mutex};

use mirror_airplay::{audio, server, Sink, State};
use tokio::sync::oneshot;

use crate::media::api::{Codec, CodecInfo};
use crate::capture;
use crate::media::aac;

pub fn run(stop: oneshot::Receiver<()>, name: String) -> Result<(), String> {
    let data_dir = crate::data_dir();
    if let Ok(identity) = std::fs::read(crate::legacy_data_dir().join("airplay.json")) {
        if let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true)
            .open(data_dir.join("airplay.json")) {
            let _ = file.write_all(&identity);
        }
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(async {
        let config = server::Config {
            name,
            hevc: false,
            data_dir,
            port: server::DEFAULT_PORT,
            advertise: true,
        };
        let _receiver = server::Server::start(config, Arc::new(Feed::default())).await?;
        let _ = stop.await;
        Ok(())
    })
}

#[derive(Default)]
struct Feed {
    sound: Mutex<Option<Sound>>,
}

impl Sink for Feed {
    fn state(&self, state: State) {
        match state {
            State::Waiting => {
                self.sound.lock().unwrap().take();
                capture::wifi_state("listening");
            }
            State::Connected(_) => capture::wifi_state("waiting-for-video"),
            State::Streaming => capture::wifi_state("streaming"),
        }
    }

    fn config(&self, description: Vec<u8>, hevc: bool, width: u32, height: u32) {
        capture::wifi_format(CodecInfo {
            codec: if hevc { Codec::Hevc } else { Codec::H264 },
            description,
            display: (width > 0 && height > 0 && width <= 8192 && height <= 8192)
                .then_some((width, height)),
        });
    }

    fn frame(&self, frame: Vec<u8>) {
        capture::push_video(frame, false);
    }

    fn audio(&self, packet: Vec<u8>) {
        let mut sound = self.sound.lock().unwrap();
        let sound = sound.get_or_insert_with(Sound::start);
        let _ = sound.packets.try_send(packet);
    }
}

struct Sound {
    packets: SyncSender<Vec<u8>>,
    stop: Arc<AtomicBool>,
}

impl Sound {
    fn start() -> Self {
        let (packets, rx) = sync_channel::<Vec<u8>>(20);
        let stop = Arc::new(AtomicBool::new(false));
        let closing = stop.clone();
        let result = std::thread::Builder::new().name("airplay-audio".into()).spawn(move || {
            let mut decoder = match aac::Decoder::new(&audio::ASC, audio::RATE) {
                Ok(decoder) => decoder,
                Err(error) => {
                    log::warn!("airplay AAC-ELD: {error}");
                    return;
                }
            };
            let mut player = match crate::media::audio::Player::with_jitter(35.0) {
                Ok(player) => player,
                Err(error) => {
                    log::warn!("airplay audio output: {error}");
                    return;
                }
            };
            while let Ok(packet) = rx.recv() {
                if closing.load(Relaxed) { break; }
                player.feed(decoder.decode(&packet));
            }
        });
        if let Err(error) = result { log::warn!("airplay audio thread: {error}"); }
        Self { packets, stop }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
    }
}
