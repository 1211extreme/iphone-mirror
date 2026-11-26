#![windows_subsystem = "windows"]
mod capture;
mod drivers;
mod locale;
mod media;
mod preview;
mod runtime;
mod settings;
mod usb;
mod wifi;
mod worker;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::Duration;

use slint::winit_030::{winit::window::WindowButtons, WinitWindowAccessor};
use slint::{ComponentHandle, PlatformError, Timer, TimerMode};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDOK, MB_DEFBUTTON2, MB_ICONQUESTION, MB_OKCANCEL};

use preview::Preview;
use runtime::{data_dir, legacy_data_dir, local_data_root, Instance};
use settings::Settings;
use worker::{Command, DriverAction, State};

slint::include_modules!();

const APP_NAME: &str = "iPhone Mirror";
static VOLUME: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static MUTED: AtomicBool = AtomicBool::new(false);

fn audio_level() -> (f32, bool) {
    (f32::from_bits(VOLUME.load(Relaxed)), MUTED.load(Relaxed))
}

fn set_audio(volume: f32, enabled: bool) {
    VOLUME.store((volume / 100.0).clamp(0.0, 1.0).to_bits(), Relaxed);
    MUTED.store(!enabled, Relaxed);
}

fn hwnd(ui: &Controls) -> Option<HWND> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    ui.window().with_winit_window(|window| {
        let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
        Some(HWND(handle.hwnd.get() as _))
    }).flatten()
}

fn stop(ui: &Controls, commands: &mpsc::Sender<Command>) {
    ui.set_stopping(true);
    ui.set_status(locale::DISCONNECTING.get(ui.get_vietnamese()).into());
    let _ = commands.send(Command::Stop);
}

fn main() -> Result<(), PlatformError> {
    let Some(_instance) = Instance::acquire().map_err(|error| PlatformError::Other(error.to_string()))? else {
        return Ok(());
    };
    runtime::init_log();
    log::info!("{APP_NAME} {} started", env!("CARGO_PKG_VERSION"));
    slint::BackendSelector::new().backend_name("winit".into()).renderer_name("femtovg".into())
        .with_winit_window_attributes_hook(|attributes| {
            attributes
                .with_resizable(false)
                .with_theme(Some(slint::winit_030::winit::window::Theme::Dark))
                .with_enabled_buttons(WindowButtons::CLOSE | WindowButtons::MINIMIZE)
        })
        .select()?;
    let ui = Controls::new()?;
    let window = ui.as_weak();
    ui.on_drag_window(move || {
        if let Some(ui) = window.upgrade() {
            ui.window().with_winit_window(|window| { let _ = window.drag_window(); });
        }
    });
    let window = ui.as_weak();
    ui.on_minimize_window(move || {
        if let Some(ui) = window.upgrade() {
            ui.window().with_winit_window(|window| window.set_minimized(true));
        }
    });
    let window = ui.as_weak();
    ui.on_close_window(move || {
        if window.upgrade().is_some_and(|ui| !ui.get_driver_busy()) { let _ = slint::quit_event_loop(); }
    });
    let window = ui.as_weak();
    ui.window().on_close_requested(move || {
        if window.upgrade().is_some_and(|ui| ui.get_driver_busy()) {
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    let original = Settings::load();
    ui.set_vietnamese(original.vietnamese);
    ui.set_volume_level(original.volume);
    ui.set_audio_enabled(original.audio);
    ui.set_wifi(original.wifi);
    ui.set_airplay_name(original.airplay_name.as_str().into());
    ui.set_airplay_draft(original.airplay_name.as_str().into());
    set_audio(original.volume, original.audio);
    let audio_ui = ui.as_weak();
    ui.on_audio_changed(move |volume, enabled| {
        set_audio(volume, enabled);
        if let Some(ui) = audio_ui.upgrade() { ui.invoke_refresh(); }
    });

    let (commands, command_rx) = mpsc::channel();
    let (updates, states) = mpsc::channel();
    let wake_ui = ui.as_weak();
    let initial_wifi = original.wifi;
    let worker = std::thread::spawn(move || {
        worker::run(command_rx, |state| {
            updates.send(state).is_ok()
                && wake_ui.upgrade_in_event_loop(|ui| ui.invoke_refresh()).is_ok()
        }, initial_wifi)
    });
    let tx = commands.clone();
    let weak = ui.as_weak();
    ui.on_mode_changed(move |wifi| {
        if let Some(ui) = weak.upgrade() {
            ui.set_ready(false);
            ui.set_status("".into());
            ui.set_status_ready(false);
            ui.set_note("".into());
            let _ = tx.send(Command::SetWifi(wifi));
            ui.invoke_refresh();
        }
    });
    let tx = commands.clone();
    let weak = ui.as_weak();
    ui.on_connect(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_ready(false);
            ui.set_active(true);
            ui.set_waiting_unlock(false);
            ui.set_status_ready(false);
            ui.set_status(locale::CONNECTING.get(ui.get_vietnamese()).into());
            let _ = tx.send(Command::Start(ui.get_airplay_name().to_string()));
        }
    });
    let tx = commands.clone();
    let weak = ui.as_weak();
    ui.on_disconnect(move || {
        if let Some(ui) = weak.upgrade() {
            stop(&ui, &tx);
            ui.invoke_refresh();
        }
    });
    let tx = commands.clone();
    let weak = ui.as_weak();
    ui.on_change_driver(move |remove| {
        if let Some(ui) = weak.upgrade() {
            let action = if remove {
                let vietnamese = ui.get_vietnamese();
                let prompt = HSTRING::from(locale::Text(
                    "Remove the mirroring driver and restore the normal USB driver?",
                    "Gỡ driver chiếu và khôi phục driver USB thông thường?",
                ).get(vietnamese));
                let title = HSTRING::from(locale::Text("Remove driver", "Xóa driver").get(vietnamese));
                let answer = unsafe { MessageBoxW(
                    hwnd(&ui),
                    PCWSTR(prompt.as_ptr()),
                    PCWSTR(title.as_ptr()),
                    MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2,
                ) };
                if answer != IDOK { return; }
                DriverAction::Remove
            } else {
                DriverAction::Install
            };
            ui.set_driver_busy(true);
            ui.set_driver_progress(0);
            let _ = tx.send(Command::Driver(action));
        }
    });

    let settings = Rc::new(RefCell::new(original));
    let timer_settings = settings.clone();
    let timer = Rc::new(Timer::default());
    let save_timer = Rc::new(Timer::default());
    let saved_settings = settings.clone();
    let save_now = save_timer.clone();
    let weak = ui.as_weak();
    ui.on_save_airplay_name(move |draft| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_active() || !ui.get_wifi() { return; }
        let Some(name) = settings::airplay_name(draft.as_str()) else {
            ui.set_airplay_name_error(1);
            return;
        };
        let mut updated = saved_settings.borrow().clone().with_ui(&ui);
        updated.airplay_name = name.into();
        if updated.save() {
            save_now.stop();
            saved_settings.replace(updated);
            ui.set_airplay_name(name.into());
            ui.set_airplay_draft(name.into());
            ui.set_airplay_name_error(0);
        } else {
            ui.set_airplay_name_error(2);
        }
    });
    let debounce = save_timer.clone();
    let tx = commands.clone();
    let weak = ui.as_weak();
    let mut state = State::default();
    let mut preview: Option<Preview> = None;
    let refresh = Rc::new(RefCell::new(move || {
        let Some(ui) = weak.upgrade() else { return };
        if let Some(update) = states.try_iter().filter(|update| update.wifi == ui.get_wifi()).last() {
            state = update;
            ui.set_ready(state.ready);
            ui.set_active(state.active);
            ui.set_pairing(state.pairing);
            ui.set_waiting_unlock(state.waiting_unlock);
            ui.set_live(state.live);
            ui.set_device_name(state.device_name.as_str().into());
            ui.set_device_present(state.device_present);
            ui.set_driver_available(state.driver.is_some());
            ui.set_driver_installed(state.driver == Some(DriverAction::Remove));
            ui.set_driver_busy(state.driver_busy);
            ui.set_driver_progress(state.driver_progress.map_or(-1, i32::from));
            if !state.active { ui.set_stopping(false); }
        }

        let live = state.live && !ui.get_stopping();
        if state.wifi == ui.get_wifi() {
            ui.set_note(state.note.get(ui.get_vietnamese()).into());
        }
        let mut current = timer_settings.borrow().clone().with_ui(&ui);
        let mut error = None;
        if live && preview.is_none() {
            if let Some(parent) = hwnd(&ui) {
                match Preview::new(parent, current.position, current.preview_scale) {
                    Ok(window) => preview = Some(window),
                    Err(reason) => {
                        log::error!("Preview: {reason}");
                        stop(&ui, &tx);
                        error = Some(locale::PREVIEW_FAILED);
                    }
                }
            }
        }
        if !live { preview = None; }
        if let Some(window) = preview.as_mut() {
            if window.closed() {
                stop(&ui, &tx);
                preview = None;
            } else {
                window.update();
                if let Some(position) = window.position() { current.position = Some(position); }
                current.preview_scale = window.scale();
            }
        }

        if *timer_settings.borrow() != current {
            timer_settings.replace(current.clone());
            debounce.start(TimerMode::SingleShot, Duration::from_millis(500), move || {
                current.save();
            });
        }
        let status = if let Some(error) = error {
            error
        } else if ui.get_stopping() {
            locale::DISCONNECTING
        } else if live {
            if preview.as_ref().is_some_and(Preview::shown) { locale::CONNECTED }
            else { locale::WAITING_FOR_VIDEO }
        } else if state.wifi == ui.get_wifi() {
            state.status
        } else {
            locale::Text::default()
        };
        if state.active || !ui.get_active() || ui.get_stopping() {
            ui.set_status_ready(matches!(status, locale::DEVICE_READY | locale::CONNECTED));
            let message = status.get(ui.get_vietnamese());
            if ui.get_status().as_str() != message {
                ui.set_status(message.into());
            }
        }
    }));
    let ui_timer = timer.clone();
    let weak = ui.as_weak();
    ui.on_refresh(move || {
        refresh.borrow_mut()();
        if weak.upgrade().is_some_and(|ui| ui.get_live() && !ui.get_stopping()) {
            if !ui_timer.running() {
                let weak = weak.clone();
                ui_timer.start(TimerMode::Repeated, Duration::from_millis(60), move || {
                    if let Some(ui) = weak.upgrade() { ui.invoke_refresh(); }
                });
            }
        } else {
            ui_timer.stop();
        }
    });
    let result = ui.run();
    settings.borrow().clone().with_ui(&ui).save();
    timer.stop();
    save_timer.stop();
    let _ = commands.send(Command::Shutdown);
    let _ = worker.join();
    result
}
