use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use windows::core::{w, HSTRING};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_Status, CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW,
    CM_Get_Parent, CM_Locate_DevNodeW, CM_DEVNODE_STATUS_FLAGS, CM_GETIDLIST_FILTER_ENUMERATOR,
    CM_GETIDLIST_FILTER_PRESENT, CM_LOCATE_DEVNODE_NORMAL, CM_PROB, CR_SUCCESS, DN_STARTED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    REG_MULTI_SZ, REG_VALUE_TYPE,
};

const NO_WINDOW: u32 = 0x0800_0000;
const ACTIONS: [&str; 2] = ["bind", "restore"];

struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str) -> Option<Self> {
        let mut h = HKEY::default();
        unsafe { RegOpenKeyExW(parent, &HSTRING::from(path), None, KEY_READ, &mut h) }
            .ok()
            .ok()?;
        Some(Self(h))
    }

    fn strings(&self, name: &str) -> Vec<String> {
        let name = HSTRING::from(name);
        let (mut kind, mut size) = (REG_VALUE_TYPE::default(), 0u32);
        if unsafe { RegQueryValueExW(self.0, &name, None, Some(&mut kind), None, Some(&mut size)) }
            .is_err()
            || size == 0
        {
            return Vec::new();
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        if unsafe {
            RegQueryValueExW(
                self.0,
                &name,
                None,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        }
        .is_err()
        {
            return Vec::new();
        }
        buf.truncate(size as usize / 2);
        let all: Vec<String> = buf
            .split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect();
        if kind == REG_MULTI_SZ {
            all
        } else {
            all.into_iter().take(1).collect()
        }
    }

    fn string(&self, name: &str) -> String {
        self.strings(name).into_iter().next().unwrap_or_default()
    }

}

impl Drop for Key {
    fn drop(&mut self) {
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn devnode(instance: &str) -> Option<u32> {
    let mut dev = 0u32;
    if unsafe { CM_Locate_DevNodeW(&mut dev, &HSTRING::from(instance), CM_LOCATE_DEVNODE_NORMAL) }
        != CR_SUCCESS
    { return None; }
    Some(dev)
}

fn device_status(dev: u32) -> (bool, CM_PROB) {
    let (mut status, mut problem) = (CM_DEVNODE_STATUS_FLAGS::default(), CM_PROB::default());
    let queried = (unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, dev, 0) }) == CR_SUCCESS;
    (queried && problem.0 == 0 && status.0 & DN_STARTED.0 != 0, problem)
}

fn hex_pid(s: &str) -> bool {
    s.len() == 4 && s.starts_with("12") && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn parse_hwid(hwid: &str) -> Option<(String, Option<u8>)> {
    let up = hwid.to_uppercase();
    let rest = up.strip_prefix("VID_05AC&PID_")?;
    let (pid, mi) = rest.split_at(rest.len().min(4));
    if !hex_pid(pid) {
        return None;
    }
    match mi {
        "" => Some((pid.into(), None)),
        m => {
            let n = m.strip_prefix("&MI_").filter(|n| n.len() == 2)?;
            Some((pid.into(), Some(u8::from_str_radix(n, 16).ok()?)))
        }
    }
}

fn present_usb_ids() -> Vec<String> {
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    for _ in 0..2 {
        let mut len = 0;
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut len, w!("USB"), flags) } != CR_SUCCESS || len == 0 {
            break;
        }
        let mut ids = vec![0u16; len as usize];
        if unsafe { CM_Get_Device_ID_ListW(w!("USB"), &mut ids, flags) } == CR_SUCCESS {
            return ids.split(|&ch| ch == 0).take_while(|id| !id.is_empty())
                .map(String::from_utf16_lossy).collect();
        }
    }
    Vec::new()
}

fn usb_registry(instance: &str) -> Option<Key> {
    Key::open(HKEY_LOCAL_MACHINE, &format!(r"SYSTEM\CurrentControlSet\Enum\{instance}"))
}

fn has_filter(key: &Key) -> bool {
    ["UpperFilters", "LowerFilters"].iter().any(|field| {
        key.strings(field).iter().any(|filter| filter.eq_ignore_ascii_case("libusb0"))
    })
}

const SCRIPT: &[u8] = include_bytes!("../driver/usb_filter.ps1");
const USB_DLL: &[u8] = include_bytes!("../driver/libusb-win32/amd64/libusb0.dll");
const DRIVER_FILES: &[(&str, &[u8])] = &[
    ("amd64/libusb0.sys", include_bytes!("../driver/libusb-win32/amd64/libusb0.sys")),
    ("amd64/libusb0.dll", USB_DLL),
    ("x86/libusb0_x86.dll", include_bytes!("../driver/libusb-win32/x86/libusb0_x86.dll")),
];

fn unpack_kit(install: bool) -> std::io::Result<PathBuf> {
    let dir = crate::data_dir().join("driver-kit");
    let files = if install { DRIVER_FILES } else { &[] };
    for (name, data) in std::iter::once(("usb_filter.ps1", SCRIPT)).chain(files.iter().copied()) {
        let path = dir.join(name);
        if !std::fs::read(&path).is_ok_and(|previous| previous == data) {
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, data)?;
        }
    }
    Ok(dir)
}

pub fn bundled_libusb_dll() -> std::io::Result<PathBuf> {
    let folder = crate::data_dir().join("driver-kit").join("amd64");
    let path = folder.join("libusb0.dll");
    if !std::fs::read(&path).is_ok_and(|previous| previous == USB_DLL) {
        std::fs::create_dir_all(&folder)?;
        std::fs::write(&path, USB_DLL)?;
    }
    Ok(path)
}

fn ps_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:X}", Sha256::digest(bytes))
}
#[derive(Debug)]
pub struct DeviceState {
    pub instance: String,
    pub serial: String,
    pub product_id: u16,
    pub family: &'static str,
    pub has_driver: bool,
    pub started: bool,
    pub problem: CM_PROB,
    pub unsafe_filter: bool,
}

pub fn device_states() -> Vec<DeviceState> {
    let mut parents = Vec::new();
    let mut filtered = HashSet::new();
    for instance in present_usb_ids() {
        let mut parts = instance.split('\\');
        parts.next();
        let Some((pid, interface)) = parts.next().and_then(parse_hwid) else { continue };
        let Some(serial) = parts.next() else { continue };
        let Some(node) = devnode(&instance) else { continue };
        let Some(key) = usb_registry(&instance) else { continue };
        if interface.is_some() {
            let mut parent = 0;
            if has_filter(&key) && unsafe { CM_Get_Parent(&mut parent, node, 0) } == CR_SUCCESS {
                filtered.insert(parent);
            }
            continue;
        }
        let family = if pid == "12AB" || (pid != "12A8" &&
            ["FriendlyName", "DeviceDesc"].iter().any(|field| key.string(field).to_ascii_lowercase().contains("ipad"))) {
            "iPad"
        } else { "iPhone" };
        let (started, problem) = device_status(node);
        let Ok(product_id) = u16::from_str_radix(&pid, 16) else { continue };
        parents.push((node, DeviceState {
            serial: serial.to_owned(),
            product_id,
            instance,
            family,
            has_driver: key.string("Service").eq_ignore_ascii_case("libusb0"),
            started,
            problem,
            unsafe_filter: has_filter(&key),
        }));
    }
    parents.into_iter().map(|(node, mut device)| {
        device.unsafe_filter |= filtered.contains(&node);
        device
    }).collect()
}

pub fn run_action(
    action: &str,
    instance: &str,
    mut report_progress: impl FnMut(u8),
) -> Result<Value, String> {
    if !ACTIONS.contains(&action) {
        return Err(format!("Unknown action: {action}"));
    }
    if !device_states()
        .iter()
        .any(|d| d.instance == instance)
    {
        return Err("That device is not connected anymore. Plug it in and try again.".into());
    }
    let kit = unpack_kit(action == "bind").map_err(|error| error.to_string())?;
    let result_path = std::env::temp_dir().join(format!("iphone-mirror-driver-{}.json", uuid_hex()));
    let progress_path = result_path.with_extension("progress");
    let hashes = DRIVER_FILES.iter().map(|(_, data)| ps_literal(&sha256(data))).collect::<Vec<_>>().join(",");
    let bootstrap = format!(
        "$ErrorActionPreference='Stop'; \
         try {{ $content=[IO.File]::ReadAllBytes({script}); \
         $sha=[Security.Cryptography.SHA256]::Create(); \
         if ([BitConverter]::ToString($sha.ComputeHash($content)).Replace('-','') -ne '{digest}') {{ exit 95 }}; \
         & ([ScriptBlock]::Create([Text.Encoding]::UTF8.GetString($content))) \
         -Action {action} -InstanceId {instance} -ResultPath {result} -BundledDir {kit} -DriverHashes @({hashes}) }} \
         catch {{ \
           $json=[Text.Encoding]::UTF8.GetBytes((@{{ok=$false; message=$_.Exception.Message; reboot=$false}} | ConvertTo-Json -Compress)); \
           $file=[IO.File]::Open({result}, 'CreateNew', 'Write', 'Read'); \
           try {{ $file.Write($json, 0, $json.Length) }} finally {{ $file.Dispose() }}; \
           exit 1 \
         }}",
        script = ps_literal(&kit.join("usb_filter.ps1").to_string_lossy()), digest = sha256(SCRIPT),
        instance = ps_literal(instance), result = ps_literal(&result_path.to_string_lossy()),
        kit = ps_literal(&kit.to_string_lossy()),
    );
    let encoded = STANDARD.encode(bootstrap.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>());
    let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let path = ps_literal(&powershell.to_string_lossy());
    let launcher = format!(
        "try {{ $p = Start-Process -FilePath {path} -Verb RunAs -WindowStyle Hidden -Wait -PassThru \
         -ArgumentList '-NoProfile -NonInteractive -EncodedCommand {encoded}'; exit $p.ExitCode }} catch {{ exit 1223 }}"
    );
    log::info!("driver action {action} (elevated)");
    let started = Instant::now();
    let mut child = Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &launcher,
        ])
        .creation_flags(NO_WINDOW)
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut shown = 0;
    let code = loop {
        if let Ok(value) = std::fs::read_to_string(&progress_path) {
            if let Ok(percent) = value.trim().parse::<u8>() {
                if percent > shown && percent < 100 {
                    shown = percent;
                    report_progress(percent);
                }
            }
        }
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? {
            break status.code();
        }
        std::thread::sleep(std::time::Duration::from_millis(120));
    };
    let _ = std::fs::remove_file(&progress_path);
    if code == Some(1223) {
        return Err("Administrator permission was not granted.".into());
    }
    if code == Some(95) {
        return Err("The embedded driver helper failed its integrity check.".into());
    }
    let read = std::fs::read(&result_path);
    let _ = std::fs::remove_file(&result_path);
    let mut result: Value = read
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&b)).ok())
        .filter(|result| result["ok"].is_boolean())
        .ok_or_else(|| {
            format!(
                "The driver tool did not report a result (exit {}). Nothing is known to have changed.",
                code.unwrap_or(-1)
            )
        })?;
    result["seconds"] = json!((started.elapsed().as_secs_f64() * 10.0).round() / 10.0);
    log::info!(
        "driver action result: ok={} message={}",
        result["ok"],
        result["message"]
    );
    Ok(result)
}

fn uuid_hex() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{:x}{:x}", t.as_nanos(), std::process::id())
}

