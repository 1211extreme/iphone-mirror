use std::ffi::c_void;
use std::path::{Path, PathBuf};

use libloading::Library;

type Open = unsafe extern "C" fn(*const u8, i32, i32, i32, i32) -> *mut c_void;
type Decode = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut i16, i32) -> i32;
type Close = unsafe extern "C" fn(*mut c_void);

const MAX_FRAMES: usize = 8192;
const DLL: &[u8] = include_bytes!("../../airplay/zlaac/zlaac.dll");

pub struct Decoder {
    handle: *mut c_void,
    decode: Decode,
    close: Close,
    output: Vec<i16>,
    _lib: Library,
}

impl Decoder {
    pub fn new(asc: &[u8], sample_rate: i32) -> Result<Self, String> {
        Self::open(&dll_path().map_err(|error| error.to_string())?, asc, sample_rate)
    }

    fn open(path: &Path, asc: &[u8], sample_rate: i32) -> Result<Self, String> {
        unsafe {
            let lib = Library::new(path).map_err(|error| error.to_string())?;
            let open = *lib.get::<Open>(b"zl_aac_open").map_err(|error| error.to_string())?;
            let decode = *lib.get::<Decode>(b"zl_aac_decode").map_err(|error| error.to_string())?;
            let close = *lib.get::<Close>(b"zl_aac_close").map_err(|error| error.to_string())?;
            let handle = open(asc.as_ptr(), asc.len() as i32, sample_rate, 2, 48_000);
            if handle.is_null() {
                return Err("Không khởi tạo được bộ giải mã AAC-ELD.".into());
            }
            Ok(Self { handle, decode, close, output: vec![0; MAX_FRAMES * 2], _lib: lib })
        }
    }

    pub fn decode(&mut self, packet: &[u8]) -> &[u8] {
        if packet.is_empty() { return &[]; }
        let frames = unsafe {
            (self.decode)(
                self.handle, packet.as_ptr(), packet.len() as i32,
                self.output.as_mut_ptr(), MAX_FRAMES as i32,
            )
        };
        let frames = (frames.max(0) as usize).min(MAX_FRAMES);
        unsafe { std::slice::from_raw_parts(self.output.as_ptr().cast::<u8>(), frames * 4) }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { (self.close)(self.handle); }
    }
}

fn dll_path() -> std::io::Result<PathBuf> {
    let dir = crate::data_dir().join("native");
    let path = dir.join("zlaac-9.0.2.dll");
    if !std::fs::read(&path).is_ok_and(|bytes| bytes == DLL) {
        std::fs::create_dir_all(&dir)?;
        let temp = dir.join(format!("zlaac-{}.tmp", std::process::id()));
        std::fs::write(&temp, DLL)?;
        if let Err(error) = std::fs::rename(&temp, &path) {
            let _ = std::fs::remove_file(temp);
            if !std::fs::read(&path).is_ok_and(|bytes| bytes == DLL) {
                return Err(error);
            }
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_aac_eld_to_stereo_pcm() {
        let data = include_bytes!("../../airplay/testdata/eld_48000.zlau");
        assert_eq!(&data[..4], b"ZLAU");
        let n = data[4] as usize;
        let rate = i32::from_le_bytes(data[5 + n..9 + n].try_into().unwrap());
        let mut decoder = Decoder::open(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("airplay/zlaac/zlaac.dll"),
            &data[5..5 + n],
            rate,
        ).unwrap();
        let mut packets = &data[9 + n..];
        let mut pcm = 0;
        while let Some(size) = packets.get(..2) {
            let len = u16::from_le_bytes(size.try_into().unwrap()) as usize;
            pcm += decoder.decode(&packets[2..len + 2]).len();
            packets = &packets[len + 2..];
        }
        assert!(pcm > 48_000 * 4 / 10);
    }
}
