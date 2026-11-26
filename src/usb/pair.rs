use std::io;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

use idevice::{lockdown::LockdownClient, pairing_file::PairingFile, IdeviceError};
use plist::{Dictionary, Value};
use rsa::{pkcs1::DecodeRsaPublicKey, pkcs1v15::SigningKey, pkcs8::{DecodePublicKey, EncodePrivateKey}, RsaPrivateKey, RsaPublicKey};
use sha2::Sha256;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB};
use windows::Win32::System::Com::CoCreateGuid;
use x509_cert::{
    builder::{Builder, CertificateBuilder, Profile},
    der::{pem::LineEnding, EncodePem},
    name::Name,
    serial_number::SerialNumber,
    spki::SubjectPublicKeyInfoOwned,
    time::Validity,
};

pub const TRUST_REQUIRED: &str = "Unlock the iPhone and tap Trust, then try again.";
pub const TRUST_DENIED: &str = "Trust was declined on the iPhone.";
const WAIT_FOR_TRUST: Duration = Duration::from_secs(85);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_REPLY: u32 = 1024 * 1024;

fn path(serial: &str) -> Option<PathBuf> {
    let mut serial = serial.replace('-', "");
    if serial.is_empty() || !serial.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    serial.make_ascii_uppercase();
    Some(crate::data_dir().join("pairing").join(format!("{serial}.bin")))
}

fn protect(bytes: &[u8], encrypt: bool) -> windows::core::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr().cast_mut() };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        if encrypt {
            CryptProtectData(&input, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)?;
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)?;
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(bytes)
    }
}

pub fn load(serial: &str) -> Option<PairingFile> {
    let bytes = std::fs::read(path(serial)?).ok()?;
    PairingFile::from_bytes(&protect(&bytes, false).ok()?).ok()
}

fn save(serial: &str, record: Dictionary) -> Result<(), Box<dyn std::error::Error>> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let path = path(serial).ok_or_else(invalid)?;
    let mut bytes = Vec::new();
    Value::Dictionary(record).to_writer_binary(&mut bytes)?;
    let encrypted = protect(&bytes, true)?;
    std::fs::create_dir_all(path.parent().ok_or_else(invalid)?)?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temp, encrypted)?;
    if let Err(error) = std::fs::rename(&temp, &path) {
        let _ = std::fs::remove_file(temp);
        return Err(error.into());
    }
    Ok(())
}

fn guid() -> windows::core::Result<String> {
    let id = unsafe { CoCreateGuid()? };
    Ok(format!("{id:?}"))
}

fn new_request(device_key: &[u8]) -> Result<(Dictionary, Vec<u8>), Box<dyn std::error::Error>> {
    let device_key = match std::str::from_utf8(device_key) {
        Ok(pem) => RsaPublicKey::from_pkcs1_pem(pem).or_else(|_| RsaPublicKey::from_public_key_pem(pem))?,
        Err(_) => RsaPublicKey::from_public_key_der(device_key)?,
    };
    let key = RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048)?;
    let host_key = RsaPublicKey::from(&key);
    let private = key.to_pkcs8_pem(LineEnding::LF)?.as_bytes().to_vec();
    let signer = SigningKey::<Sha256>::new(key);
    let validity = Validity::from_now(Duration::from_secs(10 * 365 * 24 * 60 * 60))?;
    let cert = |profile, public_key: RsaPublicKey, name, serial| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let cert = CertificateBuilder::new(profile, SerialNumber::from(serial), validity, name,
            SubjectPublicKeyInfoOwned::from_key(public_key)?, &signer)?
            .build()?;
        Ok(cert.to_pem(LineEnding::LF)?.into_bytes())
    };
    let issuer = Name::from_str("CN=iPhone Mirror")?;
    let host_cert = cert(Profile::Root, host_key, issuer.clone(), 1u8)?;
    let profile = Profile::Leaf { issuer, enable_key_agreement: false, enable_key_encipherment: true };
    let device_cert = cert(profile, device_key, Name::from_str("CN=Device")?, 2u8)?;
    let public = [
        ("HostID", Value::String(guid()?)),
        ("SystemBUID", Value::String(guid()?)),
        ("DeviceCertificate", Value::Data(device_cert)),
        ("HostCertificate", Value::Data(host_cert.clone())),
        ("RootCertificate", Value::Data(host_cert)),
    ].into_iter().collect();
    Ok((public, private))
}

pub(super) fn waiting(error: &IdeviceError) -> bool {
    matches!(error, IdeviceError::DeviceLocked | IdeviceError::GetProhibited)
        || matches!(error, IdeviceError::UnknownErrorType(reason) if reason == "PasswordProtected")
}

fn pair_request(record: &Dictionary) -> Value {
    Value::Dictionary([
        ("Label", crate::APP_NAME.into()),
        ("Request", "Pair".into()),
        ("HostName", crate::APP_NAME.into()),
        ("PairRecord", Value::Dictionary(record.clone())),
        ("ProtocolVersion", "2".into()),
        ("PairingOptions", Value::Dictionary([
            ("ExtendedPairingErrors", Value::Boolean(true)),
        ].into_iter().collect())),
    ].into_iter().collect())
}

async fn request_pair(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin + ?Sized),
    bytes: &[u8],
) -> Result<Dictionary, String> {
    stream.write_u32(bytes.len() as u32).await.map_err(|error| error.to_string())?;
    stream.write_all(bytes).await.map_err(|error| error.to_string())?;
    let size = stream.read_u32().await.map_err(|error| error.to_string())?;
    if !(1..=MAX_REPLY).contains(&size) { return Err("Invalid pairing reply size.".into()); }
    let mut reply = vec![0; size as usize];
    stream.read_exact(&mut reply).await.map_err(|error| error.to_string())?;
    plist::from_bytes(&reply).map_err(|error| error.to_string())
}

async fn wait_for_pair_reply(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin + ?Sized),
    bytes: &[u8],
    deadline: Instant,
    stop: &AtomicBool,
) -> Result<Dictionary, String> {
    let cancelled = async {
        while !stop.load(Relaxed) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    tokio::select! {
        reply = tokio::time::timeout(remaining, request_pair(stream, bytes)) => {
            reply.map_err(|_| TRUST_REQUIRED.to_string())?
        }
        () = cancelled => Err("Stopped.".into()),
    }
}

fn pair_succeeded(reply: &Dictionary) -> bool {
    reply.get("Request").and_then(Value::as_string) == Some("Pair")
        || reply.get("Result").and_then(Value::as_string) == Some("Success")
        || reply.get("EscrowBag").and_then(Value::as_data).is_some_and(|data| !data.is_empty())
}

pub async fn authorize(mut client: LockdownClient, serial: &str, stop: &AtomicBool) -> Result<(), String> {
    let deadline = Instant::now() + WAIT_FOR_TRUST;
    let check_wait = async || {
        if stop.load(Relaxed) { return Err("Stopped.".to_string()); }
        if Instant::now() >= deadline { return Err(TRUST_REQUIRED.to_string()); }
        tokio::time::sleep(Duration::from_millis(650)).await;
        Ok(())
    };
    let device_key = loop {
        if stop.load(Relaxed) { return Err("Stopped.".into()); }
        match tokio::time::timeout(REQUEST_TIMEOUT, client.get_value(Some("DevicePublicKey"), None)).await {
            Ok(Ok(Value::Data(key))) => break key,
            Ok(Err(error)) if waiting(&error) => check_wait().await?,
            Ok(Err(error)) => return Err(format!("Read iPhone public key: {error:?}")),
            Ok(Ok(_)) => return Err("The iPhone sent an invalid public key.".into()),
            Err(_) => return Err(TRUST_REQUIRED.into()),
        }
    };
    let (mut record, private) = new_request(&device_key)
        .map_err(|error| format!("Could not create pairing certificates: {error}"))?;
    record.insert("DevicePublicKey".into(), Value::Data(device_key));
    let mut bytes = Vec::new();
    pair_request(&record).to_writer_xml(&mut bytes).map_err(|error| error.to_string())?;
    let mut stream = client.idevice.get_socket().ok_or("Pairing connection closed.")?;
    loop {
        if stop.load(Relaxed) { return Err("Stopped.".into()); }
        let reply = wait_for_pair_reply(&mut *stream, &bytes, deadline, stop).await?;
        match reply.get("Error").and_then(Value::as_string) {
            Some("PairingDialogResponsePending" | "PasswordProtected" | "DeviceLocked") => check_wait().await?,
            Some("UserDeniedPairing") => return Err(TRUST_DENIED.into()),
            Some(error) => return Err(format!("iPhone pairing failed: {error}")),
            None if pair_succeeded(&reply) => {
                if let Some(bag) = reply.get("EscrowBag").and_then(Value::as_data) {
                    record.insert("EscrowBag".into(), Value::Data(bag.to_vec()));
                }
                break;
            }
            None => return Err("Unexpected iPhone pairing reply.".into()),
        }
    }
    record.insert("HostPrivateKey".into(), Value::Data(private.clone()));
    record.insert("RootPrivateKey".into(), Value::Data(private));
    record.insert("WiFiMACAddress".into(), "00:00:00:00:00:00".into());
    save(serial, record).map_err(|error| format!("Could not save pairing: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::{pkcs1::EncodeRsaPublicKey, pkcs8::EncodePublicKey};

    #[test]
    fn pairing_accepts_public_keys_in_pkcs1_and_spki_format() {
        let device = RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        let spki = RsaPublicKey::from(device).to_public_key_pem(LineEnding::LF).unwrap();
        assert!(new_request(spki.as_bytes()).is_ok());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pairing_can_wait_for_a_delayed_trust_reply_and_cancel() {
        let (mut host, mut phone) = tokio::io::duplex(1024);
        let responder = tokio::spawn(async move {
            let len = phone.read_u32().await.unwrap();
            let mut request = vec![0; len as usize];
            phone.read_exact(&mut request).await.unwrap();
            tokio::time::sleep(Duration::from_millis(25)).await;
            let reply = Dictionary::from_iter([("EscrowBag", Value::Data(vec![1]))]);
            let mut bytes = Vec::new();
            Value::Dictionary(reply).to_writer_binary(&mut bytes).unwrap();
            phone.write_u32(bytes.len() as u32).await.unwrap();
            phone.write_all(&bytes).await.unwrap();
        });
        let stop = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(2);
        let reply = wait_for_pair_reply(&mut host, b"Pair", deadline, &stop).await.unwrap();
        assert!(pair_succeeded(&reply));
        responder.await.unwrap();

        let (mut host, _phone) = tokio::io::duplex(1024);
        let deadline = Instant::now() + Duration::from_secs(2);
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(25)).await;
            stop.store(true, Relaxed);
        };
        let (result, ()) = tokio::join!(wait_for_pair_reply(&mut host, b"Pair", deadline, &stop), cancel);
        assert_eq!(result.unwrap_err(), "Stopped.");
    }

    #[test]
    fn a_cached_pairing_can_wait_for_unlock() {
        assert!(waiting(&IdeviceError::DeviceLocked));
        assert!(waiting(&IdeviceError::UnknownErrorType("PasswordProtected".into())));
        assert!(!waiting(&IdeviceError::InvalidHostID));
    }

    #[test]
    fn pairing_sends_public_fields_and_keeps_private_keys_encrypted() {
        let device = RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        let public = RsaPublicKey::from(device).to_pkcs1_pem(LineEnding::LF).unwrap();
        let (mut record, private_key) = new_request(public.as_bytes()).unwrap();
        let request = pair_request(&record);
        let fields = request.as_dictionary().unwrap()["PairRecord"].as_dictionary().unwrap();
        assert_eq!(fields.len(), 5);
        assert!(fields.keys().all(|name| !name.contains("Private")));
        record.insert("HostPrivateKey".into(), Value::Data(private_key.clone()));
        record.insert("RootPrivateKey".into(), Value::Data(private_key));
        record.insert("WiFiMACAddress".into(), "00:00:00:00:00:00".into());
        let mut clear = Vec::new();
        Value::Dictionary(record).to_writer_binary(&mut clear).unwrap();
        let cipher = protect(&clear, true).unwrap();
        assert_ne!(clear, cipher);
        let pairing = PairingFile::from_bytes(&protect(&cipher, false).unwrap()).unwrap();
        assert_eq!(pairing.host_id.len(), 36);
        assert!(!pairing.host_private_key.is_empty());
    }
}
