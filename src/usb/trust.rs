use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use idevice::{lockdown::LockdownClient, pairing_file::PairingFile, Idevice, IdeviceError};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::mux::MuxStream;
use super::pair::{self, TRUST_REQUIRED};

pub enum Purpose<'a> {
    Name,
    Verify,
    Pair { stop: &'a AtomicBool, repair: bool },
}

fn lockdown_dir() -> PathBuf {
    PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into()))
        .join("Apple")
        .join("Lockdown")
}

pub fn pair_record_path(udid: &str) -> PathBuf {
    let udid = udid.trim_matches('\0');
    let name = if udid.len() == 24 && udid.is_ascii() && !udid.contains('-') {
        format!("{}-{}", &udid[..8], &udid[8..])
    } else {
        udid.to_string()
    };
    lockdown_dir().join(format!("{name}.plist"))
}

fn load_apple_record(udid: &str) -> Option<PairingFile> {
    let mut record = plist::Value::from_file(pair_record_path(udid))
        .ok()?
        .into_dictionary()?;
    if !record.contains_key("SystemBUID") {
        let buid = plist::Value::from_file(lockdown_dir().join("SystemConfiguration.plist"))
            .ok()
            .and_then(|v| {
                v.into_dictionary()?
                    .get("SystemBUID")?
                    .as_string()
                    .map(String::from)
            })
            .unwrap_or_default();
        record.insert("SystemBUID".into(), buid.into());
    }
    if !record.contains_key("WiFiMACAddress") {
        record.insert("WiFiMACAddress".into(), "00:00:00:00:00:00".into());
    }
    let mut bytes = Vec::new();
    plist::Value::Dictionary(record)
        .to_writer_xml(&mut bytes)
        .ok()?;
    PairingFile::from_bytes(&bytes).ok()
}

pub fn has_record(udid: &str) -> bool {
    pair::load(udid).is_some() || load_apple_record(udid).is_some()
}

fn name_path(udid: &str) -> Option<PathBuf> {
    (!udid.is_empty() && udid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .then(|| crate::data_dir().join("device-names").join(format!("{udid}.txt")))
}

pub fn saved_name(udid: &str) -> Option<String> {
    let path = name_path(udid)?;
    let legacy = crate::legacy_data_dir().join("device-names").join(path.file_name()?);
    [path, legacy].into_iter().find_map(|path| {
        std::fs::read_to_string(path).ok().and_then(|name| clean_name(&name))
    })
}

fn clean_name(raw: &str) -> Option<String> {
    let name: String = raw.trim().chars().filter(|c| !c.is_control()).take(80).collect();
    (!name.trim().is_empty()).then_some(name)
}

pub fn check(stream: MuxStream, udid: &str, purpose: Purpose<'_>) -> Result<Option<String>, String> {
    let name_only = matches!(purpose, Purpose::Name);
    let timeout = Duration::from_secs(match purpose {
        Purpose::Name => 2,
        Purpose::Verify => 10,
        Purpose::Pair { .. } => 95,
    });
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let writer = stream.writer();
    let done = Arc::new(AtomicBool::new(false));
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    let (mut from_lockdown, mut to_lockdown) = tokio::io::split(theirs);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let reader = {
        let (mut stream, done) = (stream, done.clone());
        std::thread::spawn(move || {
            while !done.load(Relaxed) {
                match stream.recv(Duration::from_millis(50)) {
                    Ok(Some(d)) => {
                        if tx.send(d).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(_) => {}
                }
            }
        })
    };
    let result = rt.block_on(async {
        let down = tokio::spawn(async move {
            while let Some(d) = rx.recv().await {
                if to_lockdown.write_all(&d).await.is_err() {
                    break;
                }
            }
            let _ = to_lockdown.shutdown().await;
        });
        let up = tokio::spawn(async move {
            let mut buf = vec![0u8; 16 * 1024];
            while let Ok(n) = from_lockdown.read(&mut buf).await {
                if n == 0 || writer.send(&buf[..n]).is_err() {
                    break;
                }
            }
        });
        let session = async {
            let mut client = LockdownClient::new(Idevice::new(Box::new(ours), crate::APP_NAME));
            if name_only {
                if let Some(name) = read_name(&mut client).await {
                    return Ok(Some(name));
                }
            }
            if let Purpose::Pair { stop, repair: true } = purpose {
                pair::authorize(client, udid, stop).await?;
                return Ok(None);
            }
            let pairing = pair::load(udid).or_else(|| load_apple_record(udid));
            if let Some(pairing) = pairing {
                loop {
                    if matches!(purpose, Purpose::Pair { stop, .. } if stop.load(Relaxed)) {
                        return Err("Stopped.".into());
                    }
                    match tokio::time::timeout(Duration::from_secs(4), client.start_session(&pairing)).await {
                        Ok(Ok(_)) => break,
                        Ok(Err(IdeviceError::InvalidHostID)) => {
                            if let Purpose::Pair { stop, .. } = purpose {
                                pair::authorize(client, udid, stop).await?;
                                return Ok(None);
                            }
                            return Err(TRUST_REQUIRED.into());
                        }
                        Ok(Err(error)) if pair::waiting(&error) => {
                            if !matches!(purpose, Purpose::Pair { .. }) {
                                return Err(TRUST_REQUIRED.into());
                            }
                            tokio::time::sleep(Duration::from_millis(650)).await;
                        }
                        Ok(Err(error)) => return Err(format!("USB pairing verification failed: {error:?}")),
                        Err(_) => return Err("USB pairing verification timed out.".into()),
                    }
                }
            } else if let Purpose::Pair { stop, .. } = purpose {
                pair::authorize(client, udid, stop).await?;
                return Ok(None);
            } else {
                return Err(TRUST_REQUIRED.into());
            }
            let name = if name_only || saved_name(udid).is_none() {
                tokio::time::timeout(Duration::from_millis(600), read_name(&mut client)).await.ok().flatten()
            } else {
                None
            };
            let _ = tokio::time::timeout(Duration::from_millis(600), client.stop_session()).await;
            Ok::<_, String>(name)
        };
        let r = tokio::time::timeout(timeout, session)
            .await
            .unwrap_or_else(|_| Err(if matches!(purpose, Purpose::Pair { .. }) {
                TRUST_REQUIRED.into()
            } else {
                "timed out waiting for lockdown".into()
            }));
        up.abort();
        down.abort();
        r
    });
    done.store(true, Relaxed);
    let _ = reader.join();
    if let Ok(Some(name)) = &result {
        if let Some(path) = name_path(udid) {
            if std::fs::create_dir_all(path.parent().unwrap()).is_ok() {
                let _ = std::fs::write(path, name);
            }
        }
    }
    result
}

async fn read_name(client: &mut LockdownClient) -> Option<String> {
    client.get_value(Some("DeviceName"), None).await.ok()
        .and_then(|value| clean_name(value.as_string()?))
}

#[cfg(test)]
mod tests {
    #[test]
    fn pair_record_names() {
        let p = super::pair_record_path("00008110001A2B3C4D5E6F70");
        assert!(p.ends_with("00008110-001A2B3C4D5E6F70.plist"), "{p:?}");
        let p = super::pair_record_path("abcdef0123456789abcdef0123456789abcdef01");
        assert!(p.ends_with("abcdef0123456789abcdef0123456789abcdef01.plist"));
    }
}
