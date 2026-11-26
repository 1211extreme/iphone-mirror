use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_PROB_DRIVER_BLOCKED, CM_PROB_NEED_RESTART, CM_PROB_UNSIGNED_DRIVER,
};

use crate::{capture, drivers};
use crate::drivers::DeviceState;
use crate::locale::{self, Text};
use crate::usb::{saved_name, session};

pub enum Command {
    Start(String),
    Stop,
    SetWifi(bool),
    Driver(DriverAction),
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriverAction {
    Install,
    Remove,
}

impl DriverAction {
    fn script(self) -> &'static str {
        match self { Self::Install => "bind", Self::Remove => "restore" }
    }

    fn progress(self) -> Text {
        match self {
            Self::Install => Text("Installing driver…", "Đang cài driver…"),
            Self::Remove => Text("Removing driver…", "Đang gỡ driver…"),
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct State {
    pub wifi: bool,
    pub ready: bool,
    pub active: bool,
    pub pairing: bool,
    pub waiting_unlock: bool,
    pub live: bool,
    pub driver: Option<DriverAction>,
    pub driver_busy: bool,
    pub driver_progress: Option<u8>,
    pub status: Text,
    pub device_name: String,
    pub device_present: bool,
    pub note: Text,
}

fn ready(device: &DeviceState) -> bool {
    device.has_driver && device.started && !device.unsafe_filter
}

fn ready_device(devices: &[DeviceState]) -> Option<&DeviceState> {
    let [device] = devices else { return None };
    ready(device).then_some(device)
}

fn driver_target(devices: &[DeviceState]) -> Option<(DriverAction, &str)> {
    let [device] = devices else { return None };
    let action = if device.has_driver || device.unsafe_filter {
        DriverAction::Remove
    } else {
        DriverAction::Install
    };
    Some((action, &device.instance))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn switches_driver_action_with_the_windows_binding() {
        let mut devices = [DeviceState {
            instance: "iphone".into(), serial: "A1".into(), product_id: 0x12A8, family: "iPhone",
            has_driver: false, started: true, problem: Default::default(), unsafe_filter: false,
        }];
        assert_eq!(driver_target(&devices), Some((DriverAction::Install, "iphone")));
        devices[0].has_driver = true;
        assert_eq!(driver_target(&devices), Some((DriverAction::Remove, "iphone")));
        devices[0].started = false;
        assert!(!ready(&devices[0]));
        assert_eq!(driver_target(&devices), Some((DriverAction::Remove, "iphone")));
        devices[0].has_driver = false;
        devices[0].unsafe_filter = true;
        assert_eq!(driver_target(&devices), Some((DriverAction::Remove, "iphone")));
        devices[0].unsafe_filter = false;
        assert_eq!(driver_target(&devices), Some((DriverAction::Install, "iphone")));
        assert_eq!(driver_target(&[]), None);
    }

    #[test]
    fn usb_connect_requires_exactly_one_attached_device() {
        let device = |serial: &str, has_driver| DeviceState {
            instance: serial.into(), serial: serial.into(), product_id: 0x12A8, family: "iPhone",
            has_driver, started: true, problem: Default::default(), unsafe_filter: false,
        };
        assert!(ready_device(&[device("A1", true)]).is_some());
        assert!(ready_device(&[device("A1", true), device("B2", false)]).is_none());
    }
}

pub fn run(commands: Receiver<Command>, mut publish: impl FnMut(State) -> bool, mut wifi: bool) {
    let mut devices = Vec::new();
    let mut next_scan = Instant::now();
    let mut driver_status = None;
    let mut install_pending: Option<(String, bool)> = None;
    let mut usb_attached = false;
    let mut usb_error = None;
    let mut completed: Option<(Instant, Text)> = None;
    let mut named_device: Option<(String, Option<String>)> = None;
    let mut last_state: Option<State> = None;
    loop {
        let (running, mut phase, mut error) = capture::status();
        let live = running && phase == "streaming";
        let now = Instant::now();
        if !wifi && !running && now >= next_scan {
            let fresh = drivers::device_states();
            if fresh.iter().map(|d| &d.instance).ne(devices.iter().map(|d: &DeviceState| &d.instance)) {
                driver_status = None;
                capture::clear_error();
                phase = "idle";
                error = None;
            }
            devices = fresh;
            if !devices.is_empty() && install_pending.as_ref().is_some_and(|(pending, _)| {
                devices.iter().all(|device| &device.serial != pending)
            }) {
                install_pending = None;
            }
            let candidate = ready_device(&devices);
            let probe = candidate.map_or(Ok(false), |device| session::usb_attached(&device.serial, device.product_id));
            usb_attached = matches!(&probe, Ok(true));
            usb_error = probe.err();
            let awaiting_usb = !usb_attached && (devices.len() <= 1 || install_pending.is_some());
            next_scan = now + if awaiting_usb { Duration::from_millis(650) } else { Duration::from_secs(2) };
            if let Some(device) = candidate.filter(|device| usb_attached
                && install_pending.as_ref().is_some_and(|(serial, _)| serial == &device.serial))
            {
                install_pending = None;
                driver_status = None;
                completed = None;
                capture::start(&device.serial, device.product_id, true);
                continue;
            }
            if usb_attached && error.as_deref().is_some_and(locale::usb_transport_lost) {
                capture::clear_error();
                phase = "idle";
                error = None;
            }
            let candidate = candidate.filter(|_| usb_attached);
            if candidate.map(|device| device.serial.as_str()) != named_device.as_ref().map(|(serial, _)| serial.as_str()) {
                named_device = candidate.map(|device| {
                    let name = saved_name(&device.serial).or_else(|| session::probe_name(&device.serial, device.product_id));
                    (device.serial.clone(), name)
                });
            } else if let Some((serial, name @ None)) = named_device.as_mut() {
                *name = saved_name(serial);
            }
        }
        if running { next_scan = now; }
        let selected = ready_device(&devices).filter(|_| usb_attached);
        let device_name = |device: &DeviceState| {
            named_device.as_ref().filter(|(serial, _)| serial == &device.serial)
                .and_then(|(_, name)| name.as_deref()).unwrap_or(device.family).to_owned()
        };
        let recent = completed.filter(|(at, _)| at.elapsed() < Duration::from_secs(3));
        let driver = driver_target(&devices).map(|(action, _)| action);
        let driver_notice = match devices.as_slice() {
            [device] if matches!(device.problem, CM_PROB_DRIVER_BLOCKED | CM_PROB_UNSIGNED_DRIVER) => Some(locale::DRIVER_BLOCKED),
            [device] if device.problem == CM_PROB_NEED_RESTART => Some(locale::DRIVER_RESTART),
            _ if install_pending.as_ref().is_some_and(|(_, reboot)| *reboot) => Some(locale::DRIVER_RESTART),
            _ => None,
        };
        let state = if wifi {
            State {
                wifi: true,
                ready: !running,
                active: running,
                live,
                device_name: "AirPlay".into(),
                status: if phase == "listening" {
                    Text("On iPhone, select the AirPlay name above.", "Trên iPhone, chọn tên AirPlay ở trên.")
                } else if phase == "waiting-for-video" {
                    locale::WAITING_FOR_VIDEO
                } else if running {
                    locale::CONNECTING
                } else {
                    error.as_deref().map_or(Text::default(), |error| locale::capture_error(true, error))
                },
                ..State::default()
            }
        } else { State {
            wifi: false,
            ready: selected.is_some(),
            active: running,
            live,
            pairing: phase == "pairing",
            waiting_unlock: phase == "waiting-unlock",
            driver,
            driver_busy: false,
            driver_progress: recent.map(|_| 100),
            device_name: if let [device] = devices.as_slice() { device_name(device) } else { "iPhone".into() },
            device_present: !devices.is_empty(),
            note: if !running && devices.len() <= 1 && install_pending.is_some() && driver_notice.is_none() {
                Text(
                    "If the cable is already plugged in, unplug it and plug it back in.",
                    "Nếu đã cắm cáp mà app chưa nhận iPhone, hãy rút cáp ra rồi cắm lại.",
                )
            } else { Text::default() },
            status: if matches!(phase, "pairing" | "waiting-unlock") { locale::WAITING_FOR_TRUST }
            else if phase == "recovering-usb" { Text("Reconnecting over USB…", "Đang kết nối lại USB…") }
            else if running { locale::CONNECTING }
            else if devices.len() > 1 { Text("Unplug the other devices to connect.", "Rút bớt thiết bị để kết nối.") }
            else if let Some(status) = driver_notice.or(driver_status) { status }
            else if let Some(error) = usb_error.as_deref() { locale::usb_capture_error(error, false) }
            else if install_pending.is_some() {
                Text("Driver installed. Plug in your iPhone to connect.", "Đã tải xong driver. Hãy cắm cáp vào iPhone để kết nối.")
            }
            else if let Some((_, status)) = recent { status }
            else if let Some(error) = error.as_deref() { locale::usb_capture_error(error, selected.is_some()) }
            else if selected.is_some() { locale::DEVICE_READY }
            else if ready_device(&devices).is_some() { locale::DRIVER_NOT_ATTACHED }
            else if driver == Some(DriverAction::Remove) { Text("Reconnect the cable. If needed, reinstall the driver.", "Rút cắm lại cáp. Nếu cần, hãy cài lại driver.") }
            else if driver == Some(DriverAction::Install) { Text("Install the driver first.", "Hãy tải driver trước.") }
            else { Text("Plug in your iPhone with a data cable.", "Cắm iPhone bằng cáp dữ liệu.") },
        }};
        if last_state.as_ref() != Some(&state) {
            if !publish(state.clone()) { break; }
            last_state = Some(state.clone());
        }
        let command = if running {
            commands.recv_timeout(Duration::from_millis(if live { 300 } else { 75 }))
        } else if wifi {
            commands.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            let deadline = recent.map_or(next_scan, |(at, _)| next_scan.min(at + Duration::from_secs(3)));
            commands.recv_timeout(deadline.saturating_duration_since(Instant::now()))
        };
        match command {
            Ok(Command::SetWifi(enabled)) if !capture::running() => {
                wifi = enabled;
                capture::clear_error();
                driver_status = None;
                completed = None;
                last_state = None;
                next_scan = Instant::now();
            }
            Ok(Command::Start(name)) if wifi && !capture::running() => {
                last_state = None;
                capture::start_wifi(name);
            }
            Ok(Command::Start(_)) if !wifi => {
                last_state = None;
                if capture::status().1 == "waiting-unlock" {
                    capture::stop();
                }
                if capture::running() { continue; }
                let current = drivers::device_states();
                next_scan = Instant::now();
                driver_status = None;
                completed = None;
                if let (Some(previous), Some(device)) = (selected, ready_device(&current)) {
                    if previous.instance == device.instance {
                        capture::start(&device.serial, device.product_id, false);
                    }
                }
                devices = current;
            }
            Ok(Command::Stop) => {
                capture::stop();
                capture::clear_error();
                next_scan = Instant::now();
            }
            Ok(Command::Driver(requested)) if !wifi && !capture::running() => {
                completed = None;
                install_pending = None;
                let expected = driver_target(&devices).filter(|(action, _)| *action == requested);
                let current = drivers::device_states();
                if let Some((action, instance)) = driver_target(&current).filter(|target| Some(*target) == expected) {
                    let busy = State {
                        ready: false, driver_busy: true, driver_progress: Some(0),
                        status: action.progress(),
                        ..state
                    };
                    publish(busy.clone());
                    match drivers::run_action(action.script(), instance, |percent| {
                        publish(State { driver_progress: Some(percent), ..busy.clone() });
                    }) {
                        Ok(result) if result["ok"] == true => {
                            let message = match action {
                                DriverAction::Install => Text("Driver installed.", "Đã cài driver."),
                                DriverAction::Remove => Text("Driver removed.", "Đã gỡ driver."),
                            };
                            completed = Some((Instant::now(), message));
                            let reboot = result["reboot"] == true;
                            driver_status = reboot.then_some(locale::DRIVER_RESTART);
                            if action == DriverAction::Install {
                                if let [device] = current.as_slice() {
                                    install_pending = Some((device.serial.clone(), reboot));
                                }
                            }
                            publish(State {
                                ready: false, driver_busy: false, driver_progress: Some(100),
                                status: driver_status.unwrap_or(message),
                                ..busy
                            });
                        }
                        Ok(result) => {
                            driver_status = Some(locale::driver_error(result["message"].as_str().unwrap_or_default(), action == DriverAction::Remove));
                        }
                        Err(error) => {
                            log::warn!("Driver: {error}");
                            driver_status = Some(locale::driver_error(&error, action == DriverAction::Remove));
                        }
                    }
                } else {
                    driver_status = Some(Text("The device changed. Reconnect and try again.", "Thiết bị đã thay đổi. Rút cắm lại và thử lại."));
                }
                last_state = None;
                next_scan = Instant::now();
            }
            Ok(Command::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            _ => {}
        }
    }
    capture::stop();
}
