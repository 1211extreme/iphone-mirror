
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use plist::{Dictionary, Value};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::AbortHandle;

use crate::fairplay::FairPlay;
use crate::identity::Identity;
use crate::info::{Receiver, PORT};
use crate::pair::PairVerify;
use crate::{mirror, session_key, stream_key_iv, Sink, State};

pub struct Config {
    pub name: String,
    pub hevc: bool,
    pub data_dir: PathBuf,
    pub port: u16,
    pub advertise: bool,
}

#[derive(Clone, Copy)]
pub struct AudioKeys {
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

#[derive(Default)]
struct Streams {
    client: Option<SocketAddr>,
    rtsp: HashMap<SocketAddr, AbortHandle>,
    mirror: Option<AbortHandle>,
    video: Vec<AbortHandle>,
    audio: Vec<AbortHandle>,
    timing: Option<AbortHandle>,
}

impl Streams {
    fn close(&mut self) {
        for h in self
            .mirror
            .take()
            .into_iter()
            .chain(self.video.drain(..))
            .chain(self.audio.drain(..))
        {
            h.abort();
        }
        if let Some(h) = self.timing.take() {
            h.abort();
        }
    }
}

struct Inner {
    id: Identity,
    cfg: Config,
    sink: Arc<dyn Sink>,
    streams: Mutex<Streams>,
}

pub struct Server {
    inner: Arc<Inner>,
    accept: AbortHandle,
    _advert: Option<crate::mdns::Advert>,
    pub port: u16,
}

impl Server {
    pub async fn start(cfg: Config, sink: Arc<dyn Sink>) -> Result<Self, String> {
        let host = if cfg.advertise { "0.0.0.0" } else { "127.0.0.1" };
        let listener = TcpListener::bind((host, cfg.port))
            .await
            .map_err(|e| {
                format!(
                    "Could not open the AirPlay port ({e}). Close another receiver and retry."
                )
            })?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let inner = Arc::new(Inner {
            id: Identity::load(&cfg.data_dir),
            cfg,
            sink,
            streams: Mutex::new(Streams::default()),
        });
        let advert = if inner.cfg.advertise {
            Some(crate::mdns::Advert::start(&inner.receiver(), port)?)
        } else {
            None
        };
        let me = inner.clone();
        let accept = tokio::spawn(async move {
            loop {
                let (s, peer) = match listener.accept().await {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!("airplay: accept failed: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        continue;
                    }
                };
                let me2 = me.clone();
                let mut streams = me.streams.lock().unwrap();
                streams.rtsp.retain(|_, handle| !handle.is_finished());
                if streams.rtsp.len() >= 8 { continue; }
                let task = tokio::spawn(async move { me2.rtsp(s, peer).await });
                streams.rtsp.insert(peer, task.abort_handle());
            }
        })
        .abort_handle();
        log::info!("airplay: receiver \"{}\" on port {port}", inner.cfg.name);
        inner.sink.state(State::Waiting);
        Ok(Self {
            inner,
            accept,
            _advert: advert,
            port,
        })
    }

    pub fn stop(&self) {
        self.accept.abort();
        let mut s = self.inner.streams.lock().unwrap();
        s.close();
        for (_, h) in s.rtsp.drain() {
            h.abort();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Conn {
    peer: SocketAddr,
    fairplay: FairPlay,
    pair: PairVerify,
    keys: Option<AudioKeys>,
}

fn bplist(d: Dictionary) -> Vec<u8> {
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(d)).expect("plist to memory");
    out
}

fn parse(body: &[u8]) -> Dictionary {
    Value::from_reader(std::io::Cursor::new(body))
        .ok()
        .and_then(Value::into_dictionary)
        .unwrap_or_default()
}

fn unsigned(v: Option<&Value>) -> u64 {
    match v.and_then(Value::as_signed_integer) {
        Some(i) => i as u64,
        None => v.and_then(Value::as_unsigned_integer).unwrap_or(0),
    }
}

impl Inner {
    fn receiver(&self) -> Receiver<'_> {
        Receiver {
            id: &self.id,
            name: &self.cfg.name,
            hevc: self.cfg.hevc,
        }
    }

    async fn rtsp(self: Arc<Self>, stream: TcpStream, peer: SocketAddr) {
        let ip = peer.ip().to_string();
        log::info!("airplay: connection from {ip}");
        let (r, mut w) = stream.into_split();
        let mut r = BufReader::new(r);
        let mut conn = Conn {
            peer,
            fairplay: FairPlay::default(),
            pair: PairVerify::default(),
            keys: None,
        };
        while let Some(req) = crate::rtsp::read(&mut r).await {
            let (status, extra, body) = self.dispatch(&mut conn, &req).await;
            if !(req.method == "POST" && req.url == "/feedback") {
                log::info!(
                    "airplay: {} {} ({} bytes) -> {status} ({} bytes)",
                    req.method,
                    req.url,
                    req.body.len(),
                    body.len()
                );
            }
            let cseq = req.headers.get("cseq").map(String::as_str).unwrap_or("0");
            if w.write_all(&crate::rtsp::reply(status, cseq, &extra, &body))
                .await
                .is_err()
            {
                break;
            }
            let idle = {
                let s = self.streams.lock().unwrap();
                s.mirror.is_none() && s.audio.is_empty()
            };
            if req.method == "TEARDOWN" && idle {
                break;
            }
        }
        log::info!("airplay: {ip} disconnected");
        let mut s = self.streams.lock().unwrap();
        if s.client == Some(peer) {
            s.client = None;
            s.close();
            drop(s);
            self.sink.state(State::Waiting);
        }
    }

    async fn dispatch(
        self: &Arc<Self>,
        conn: &mut Conn,
        req: &crate::rtsp::Request,
    ) -> (&'static str, Vec<(&'static str, String)>, Vec<u8>) {
        const OK: &str = "200 OK";
        const BUSY: (&str, Vec<(&str, String)>, Vec<u8>) = ("453 Not Enough Bandwidth", Vec::new(), Vec::new());
        let bplist_type = || {
            vec![(
                "Content-Type",
                "application/x-apple-binary-plist".to_string(),
            )]
        };
        let octet = || vec![("Content-Type", "application/octet-stream".to_string())];
        match (req.method.as_str(), req.url.as_str()) {
            ("GET", "/info") => {
                let ct = req.headers.get("content-type").map(String::as_str);
                (OK, bplist_type(), self.receiver().info(ct, &req.body))
            }
            ("POST", "/pair-setup") => (OK, octet(), self.id.pk().to_vec()),
            ("POST", "/pair-verify") => (OK, octet(), conn.pair.handle(&self.id.key, &req.body)),
            ("POST", "/fp-setup") => match conn.fairplay.handle(&req.body) {
                Some(b) => (OK, octet(), b),
                None => ("501 Not Implemented", vec![], vec![]),
            },
            ("OPTIONS", _) => (
                OK,
                vec![(
                    "Public",
                    "SETUP, RECORD, FLUSH, TEARDOWN, OPTIONS, GET_PARAMETER, SET_PARAMETER".into(),
                )],
                vec![],
            ),
            ("SETUP", _) => match self.setup(conn, &req.body).await {
                Some(reply) => (OK, bplist_type(), reply),
                None => BUSY,
            },
            ("GET_PARAMETER", _) if req.body.windows(6).any(|w| w == b"volume") => (
                OK,
                vec![("Content-Type", "text/parameters".into())],
                b"volume: 0.000000\r\n".to_vec(),
            ),
            ("RECORD", _) if self.streams.lock().unwrap().client != Some(conn.peer) => BUSY,
            ("RECORD", _) => (
                OK,
                vec![
                    ("Audio-Latency", "11025".into()),
                    ("Audio-Jack-Status", "connected; type=analog".into()),
                ],
                vec![],
            ),
            ("TEARDOWN", _) => {
                let d = parse(&req.body);
                let types: Vec<u64> = d
                    .get("streams")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .map(|s| unsigned(s.as_dictionary().and_then(|d| d.get("type"))))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut s = self.streams.lock().unwrap();
                if s.client != Some(conn.peer) { return BUSY; }
                if types.is_empty() || types.contains(&110) {
                    for h in s.video.drain(..) { h.abort(); }
                    if let Some(h) = s.mirror.take() {
                        h.abort();
                    }
                }
                if types.is_empty() || types.contains(&96) {
                    for h in s.audio.drain(..) {
                        h.abort();
                    }
                }
                drop(s);
                if types.is_empty() {
                    self.sink.state(State::Waiting);
                }
                (OK, vec![], vec![])
            }
            _ => (OK, vec![], vec![]),
        }
    }

    async fn setup(self: &Arc<Self>, conn: &mut Conn, body: &[u8]) -> Option<Vec<u8>> {
        if self.streams.lock().unwrap().client.is_some_and(|owner| owner != conn.peer) {
            return None;
        }
        let req = parse(body);
        let mut res = Dictionary::new();
        if let (Some(ekey), Some(eiv)) = (
            req.get("ekey").and_then(Value::as_data),
            req.get("eiv")
                .and_then(Value::as_data)
                .and_then(|d| <[u8; 16]>::try_from(d).ok()),
        ) {
            let fp = match conn.fairplay.decrypt(ekey) {
                Ok(k) => k,
                Err(e) => {
                    log::warn!("airplay: {e}");
                    return Some(bplist(res));
                }
            };
            conn.keys = Some(AudioKeys {
                key: session_key(&fp, conn.pair.secret.as_ref()),
                iv: eiv,
            });
            {
                let mut s = self.streams.lock().unwrap();
                if s.client.is_some_and(|owner| owner != conn.peer) { return None; }
                s.close();
                s.client = Some(conn.peer);
            }
            let s = |k: &str| req.get(k).and_then(Value::as_string);
            let name = s("name")
                .or(s("model"))
                .unwrap_or("iPhone/iPad")
                .to_string();
            log::info!("airplay: {name} ({}) connected", s("model").unwrap_or(""));
            self.sink.state(State::Connected(name));
            if let Ok(sock) = UdpSocket::bind("0.0.0.0:0").await {
                let port = sock.local_addr().map(|a| a.port()).unwrap_or(0);
                res.insert("timingPort".into(), Value::Integer(port.into()));
                res.insert("eventPort".into(), Value::Integer(0.into()));
                let their = unsigned(req.get("timingPort")) as u16;
                let peer = conn.peer.ip();
                let task = tokio::spawn(async move {
                    if their == 0 {
                        return std::future::pending().await;
                    }
                    ntp_requests(sock, peer, their).await
                });
                self.streams.lock().unwrap().timing = Some(task.abort_handle());
            }
        }
        let mut streams = Vec::new();
        for st in req
            .get("streams")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some((d, Some(keys))) = st.as_dictionary().map(|d| (d, conn.keys)) else {
                continue;
            };
            match unsigned(d.get("type")) {
                110 => {
                    let id = unsigned(d.get("streamConnectionID"));
                    log::info!("airplay: video stream id {id}");
                    let (key, iv) = stream_key_iv(&keys.key, id);
                    if let Some(port) = self.start_mirror(conn.peer.ip(), key, iv).await {
                        streams.push(Value::Dictionary(
                            [("dataPort", port as u64), ("type", 110)]
                                .into_iter()
                                .map(|(k, v)| (k.to_string(), Value::Integer(v.into())))
                                .collect(),
                        ));
                    }
                }
                96 => {
                    let (Ok(data), Ok(control)) = (
                        UdpSocket::bind("0.0.0.0:0").await,
                        UdpSocket::bind("0.0.0.0:0").await,
                    ) else {
                        continue;
                    };
                    let ports = (
                        data.local_addr().map(|a| a.port()).unwrap_or(0),
                        control.local_addr().map(|a| a.port()).unwrap_or(0),
                    );
                    let ct = unsigned(d.get("ct"));
                    log::info!(
                        "airplay: audio stream ct={ct} spf={:?}",
                        d.get("spf").and_then(Value::as_unsigned_integer)
                    );
                    let sink = self.sink.clone();
                    let task = tokio::spawn(async move {
                        let _control = control;
                        crate::audio::run(data, keys.key, keys.iv, ct, &*sink).await;
                    });
                    let mut s = self.streams.lock().unwrap();
                    for h in s.audio.drain(..) {
                        h.abort();
                    }
                    s.audio.push(task.abort_handle());
                    drop(s);
                    streams.push(Value::Dictionary(
                        [
                            ("dataPort", ports.0 as u64),
                            ("controlPort", ports.1 as u64),
                            ("type", 96),
                        ]
                        .into_iter()
                        .map(|(k, v)| (k.to_string(), Value::Integer(v.into())))
                        .collect(),
                    ));
                }
                _ => {}
            }
        }
        if !streams.is_empty() {
            res.insert("streams".into(), Value::Array(streams));
        }
        Some(bplist(res))
    }

    async fn start_mirror(self: &Arc<Self>, sender: std::net::IpAddr, key: [u8; 16], iv: [u8; 16]) -> Option<u16> {
        let listener = TcpListener::bind("0.0.0.0:0").await.ok()?;
        let port = listener.local_addr().ok()?.port();
        let sink = self.sink.clone();
        let streams = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            let mut n = 0;
            loop {
                let (s, peer) = match listener.accept().await {
                    Ok(v) => v,
                    Err(e) => {
                        log::warn!("airplay: video accept failed: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        continue;
                    }
                };
                if peer.ip() != sender { continue; }
                n += 1;
                log::info!("airplay: video connection #{n} from {peer}");
                quick_ack(&s);
                let sink = sink.clone();
                let t = tokio::spawn(async move { mirror::run(s, key, iv, &*sink).await });
                if let Some(me) = streams.upgrade() {
                    let mut streams = me.streams.lock().unwrap();
                    streams.video.retain(|handle| !handle.is_finished());
                    if streams.video.len() >= 2 { streams.video.remove(0).abort(); }
                    streams.video.push(t.abort_handle());
                } else {
                    t.abort();
                }
            }
        });
        let mut s = self.streams.lock().unwrap();
        if let Some(h) = s.mirror.replace(task.abort_handle()) {
            h.abort();
        }
        Some(port)
    }
}

async fn ntp_requests(sock: UdpSocket, peer: std::net::IpAddr, port: u16) {
    loop {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
            + 2_208_988_800.0;
        let mut pkt = vec![0x80, 0xD2, 0x00, 0x07];
        pkt.extend([0; 20]);
        pkt.extend((now as u32).to_be_bytes());
        pkt.extend((((now % 1.0) * 4_294_967_296.0) as u32).to_be_bytes());
        if sock.send_to(&pkt, (peer, port)).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

pub const DEFAULT_PORT: u16 = PORT;

fn quick_ack(stream: &TcpStream) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{WSAIoctl, SIO_TCP_SET_ACK_FREQUENCY, SOCKET};

    let frequency: u32 = 1;
    let mut returned = 0;
    unsafe {
        let _ = WSAIoctl(
            SOCKET(stream.as_raw_socket() as usize),
            SIO_TCP_SET_ACK_FREQUENCY,
            Some((&frequency as *const u32).cast()),
            4,
            None,
            0,
            &mut returned,
            None,
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};

    struct TestSink;
    impl Sink for TestSink {
        fn state(&self, _: State) {}
        fn config(&self, _: Vec<u8>, _: bool, _: u32, _: u32) {}
        fn frame(&self, _: Vec<u8>) {}
    }

    #[tokio::test]
    async fn another_connection_cannot_change_the_active_session() {
        let owner = "127.0.0.1:8400".parse().unwrap();
        let receiver = Arc::new(Inner {
            id: Identity { key: ed25519_dalek::SigningKey::from_bytes(&[0; 32]), mac: String::new() },
            cfg: Config { name: "Device Mirror".into(), hevc: false, data_dir: PathBuf::new(), port: 0, advertise: false },
            sink: Arc::new(TestSink),
            streams: Mutex::new(Streams { client: Some(owner), ..Default::default() }),
        });
        let mut other = Conn {
            peer: "127.0.0.1:8401".parse().unwrap(),
            fairplay: FairPlay::default(),
            pair: PairVerify::default(),
            keys: None,
        };
        for method in ["SETUP", "RECORD", "TEARDOWN"] {
            let req = crate::rtsp::Request { method: method.into(), url: "/".into(), headers: HashMap::new(), body: Vec::new() };
            assert!(receiver.dispatch(&mut other, &req).await.0.starts_with("453 "));
            assert_eq!(receiver.streams.lock().unwrap().client, Some(owner));
        }
    }

    #[tokio::test]
    async fn advertises_receiver_identity_over_rtsp() {
        let dir = std::env::temp_dir().join(format!("mirror-airplay-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = async {
            let server = Server::start(Config {
                name: "Device Mirror".into(),
                hevc: false,
                data_dir: dir.clone(),
                port: 0,
                advertise: false,
            }, Arc::new(TestSink)).await.unwrap();
            let mut client = BufReader::new(TcpStream::connect(("127.0.0.1", server.port)).await.unwrap());
            client.get_mut().write_all(b"GET /info RTSP/1.0\r\nCSeq: 4\r\n\r\n").await.unwrap();
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(client.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" { break; }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            client.read_exact(&mut body).await.unwrap();
            let info = Value::from_reader(std::io::Cursor::new(body)).unwrap();
            assert_eq!(info.as_dictionary().unwrap()["name"].as_string(), Some("Device Mirror"));
        };
        tokio::time::timeout(Duration::from_secs(3), run).await.unwrap();
        std::fs::remove_file(dir.join("airplay.json")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
