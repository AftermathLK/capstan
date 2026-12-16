use std::sync::Arc;
use std::thread;

use anyhow::{anyhow, Result};
use crossbeam_channel::Receiver;
use eframe::egui;
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use parking_lot::Mutex;
use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::ui::icon::tray_icon_for_status;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayStatus {
    Idle,
    Recording,
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellCommand {
    ToggleStartStop,
    TogglePause,
    SelectRegion,
    ToggleWindowVisibility,
    Quit,
}

#[derive(Default)]
struct BoundHotkeyIds {
    start_stop: Option<u32>,
    pause: Option<u32>,
    region: Option<u32>,
}

pub struct TrayAndHotkeys {
    hotkey_manager: Option<GlobalHotKeyManager>,
    hk_start_stop: Option<HotKey>,
    hk_pause: Option<HotKey>,
    hk_region: Option<HotKey>,
    bound_ids: Arc<Mutex<BoundHotkeyIds>>,
    tray: Option<TrayIcon>,
    cmd_rx: Receiver<ShellCommand>,
    last_status: TrayStatus,
}

impl TrayAndHotkeys {
    pub fn new(
        start_stop_spec: &str,
        pause_spec: &str,
        region_spec: &str,
        main_hwnd: Option<isize>,
        egui_ctx: egui::Context,
    ) -> Self {
        let menu = Menu::new();
        let item_show_hide = MenuItem::new("Show / Hide Capstan", true, None);
        let item_start_stop = MenuItem::new("Start / Stop Recording", true, None);
        let item_pause = MenuItem::new("Pause / Resume", true, None);
        let item_region = MenuItem::new("Select Region...", true, None);
        let item_quit = MenuItem::new("Quit Capstan", true, None);

        let menu_show_hide = item_show_hide.id().clone();
        let menu_start_stop = item_start_stop.id().clone();
        let menu_pause = item_pause.id().clone();
        let menu_region = item_region.id().clone();
        let menu_quit = item_quit.id().clone();

        let _ = menu.append(&item_show_hide);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_start_stop);
        let _ = menu.append(&item_pause);
        let _ = menu.append(&item_region);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&item_quit);

        let tray = tray_icon_for_status(TrayStatus::Idle)
            .and_then(|icon| {
                TrayIconBuilder::new()
                    .with_menu(Box::new(menu))
                    .with_menu_on_left_click(false)
                    .with_tooltip("Capstan — Idle")
                    .with_icon(icon)
                    .build()
                    .map_err(|e| anyhow!("TrayIconBuilder failed: {e}"))
            })
            .map_err(|e| warn!("System tray unavailable: {e}"))
            .ok();

        let hotkey_manager = GlobalHotKeyManager::new()
            .map_err(|e| warn!("GlobalHotKeyManager unavailable: {e}"))
            .ok();

        let bound_ids = Arc::new(Mutex::new(BoundHotkeyIds::default()));
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<ShellCommand>();

        // Dedicated background event bridge so global hotkeys & tray clicks wake
        // the window even if it is minimized/hidden in the system tray!
        let ids_clone = Arc::clone(&bound_ids);
        let _ = thread::Builder::new()
            .name("capstan-shell-events".into())
            .spawn(move || {
                let hk_rx = GlobalHotKeyEvent::receiver();
                let menu_rx = MenuEvent::receiver();
                let tray_rx = TrayIconEvent::receiver();

                loop {
                    let cmd: Option<ShellCommand> = crossbeam_channel::select! {
                        recv(hk_rx) -> msg => {
                            msg.ok().and_then(|ev| {
                                if ev.state != HotKeyState::Pressed {
                                    return None;
                                }
                                let ids = ids_clone.lock();
                                if ids.start_stop == Some(ev.id) {
                                    Some(ShellCommand::ToggleStartStop)
                                } else if ids.pause == Some(ev.id) {
                                    Some(ShellCommand::TogglePause)
                                } else if ids.region == Some(ev.id) {
                                    Some(ShellCommand::SelectRegion)
                                } else {
                                    None
                                }
                            })
                        }
                        recv(menu_rx) -> msg => {
                            msg.ok().and_then(|ev| {
                                if ev.id == menu_show_hide {
                                    Some(ShellCommand::ToggleWindowVisibility)
                                } else if ev.id == menu_start_stop {
                                    Some(ShellCommand::ToggleStartStop)
                                } else if ev.id == menu_pause {
                                    Some(ShellCommand::TogglePause)
                                } else if ev.id == menu_region {
                                    Some(ShellCommand::SelectRegion)
                                } else if ev.id == menu_quit {
                                    Some(ShellCommand::Quit)
                                } else {
                                    None
                                }
                            })
                        }
                        recv(tray_rx) -> msg => {
                            msg.ok().and_then(|ev| {
                                // Windows sends both down and up for a single click.
                                if matches!(ev, TrayIconEvent::Click {
                                    button: MouseButton::Left,
                                    button_state: MouseButtonState::Up,
                                    ..
                                }) {
                                    Some(ShellCommand::ToggleWindowVisibility)
                                } else {
                                    None
                                }
                            })
                        }
                    };

                    if let Some(c) = cmd {
                        if cmd_tx.send(c).is_err() {
                            break;
                        }
                        // Ensure Win32 window wakes up if hidden/minimized so egui::update runs!
                        #[cfg(windows)]
                        if let Some(h) = main_hwnd {
                            unsafe {
                                use windows::Win32::Foundation::HWND;
                                use windows::Win32::UI::WindowsAndMessaging::{
                                    IsIconic, IsWindowVisible, ShowWindow, SW_SHOWNOACTIVATE,
                                };
                                let hwnd = HWND(h as *mut _);
                                if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                                }
                            }
                        }
                        egui_ctx.request_repaint();
                    }
                }
            });

        let mut this = Self {
            hotkey_manager,
            hk_start_stop: None,
            hk_pause: None,
            hk_region: None,
            bound_ids,
            tray,
            cmd_rx,
            last_status: TrayStatus::Idle,
        };

        if let Err(e) = this.register_hotkeys(start_stop_spec, pause_spec, region_spec) {
            warn!("Initial hotkey registration partial/failed: {e}");
        }

        this
    }

    pub fn register_hotkeys(
        &mut self,
        start_stop_spec: &str,
        pause_spec: &str,
        region_spec: &str,
    ) -> Result<()> {
        let Some(mgr) = &self.hotkey_manager else {
            return Err(anyhow!("Global hotkey manager not initialized"));
        };

        // Unregister any existing bindings first.
        for old in [
            self.hk_start_stop.take(),
            self.hk_pause.take(),
            self.hk_region.take(),
        ]
        .into_iter()
        .flatten()
        {
            let _ = mgr.unregister(old);
        }

        let mut errors = Vec::new();

        match parse_hotkey(start_stop_spec) {
            Ok(hk) => match mgr.register(hk) {
                Ok(()) => {
                    self.hk_start_stop = Some(hk);
                    info!(shortcut = start_stop_spec, "Registered Start/Stop hotkey");
                }
                Err(e) => errors.push(format!("Start/Stop ({start_stop_spec}): {e}")),
            },
            Err(e) => errors.push(format!("Start/Stop: {e}")),
        }

        match parse_hotkey(pause_spec) {
            Ok(hk) => match mgr.register(hk) {
                Ok(()) => {
                    self.hk_pause = Some(hk);
                    info!(shortcut = pause_spec, "Registered Pause/Resume hotkey");
                }
                Err(e) => errors.push(format!("Pause/Resume ({pause_spec}): {e}")),
            },
            Err(e) => errors.push(format!("Pause/Resume: {e}")),
        }

        match parse_hotkey(region_spec) {
            Ok(hk) => match mgr.register(hk) {
                Ok(()) => {
                    self.hk_region = Some(hk);
                    info!(shortcut = region_spec, "Registered Region Select hotkey");
                }
                Err(e) => errors.push(format!("Region Select ({region_spec}): {e}")),
            },
            Err(e) => errors.push(format!("Region Select: {e}")),
        }

        {
            let mut ids = self.bound_ids.lock();
            ids.start_stop = self.hk_start_stop.map(|h| h.id());
            ids.pause = self.hk_pause.map(|h| h.id());
            ids.region = self.hk_region.map(|h| h.id());
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(anyhow!(errors.join("; ")))
        }
    }

    pub fn set_status(&mut self, status: TrayStatus) {
        if self.last_status == status {
            return;
        }
        self.last_status = status;
        if let Some(tray) = &self.tray {
            if let Ok(icon) = tray_icon_for_status(status) {
                let _ = tray.set_icon(Some(icon));
            }
            let tip = match status {
                TrayStatus::Idle => "Capstan — Idle",
                TrayStatus::Recording => "Capstan — Recording",
                TrayStatus::Paused => "Capstan — Paused",
            };
            let _ = tray.set_tooltip(Some(tip));
        }
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    /// Drains all pending global hotkey and system tray events without blocking.
    pub fn poll_commands(&self) -> Vec<ShellCommand> {
        let mut out = Vec::new();
        while let Ok(cmd) = self.cmd_rx.try_recv() {
            out.push(cmd);
        }
        out
    }
}

/// Parses human-readable hotkey specs like `"Ctrl+Shift+R"` or `"Alt+F9"`.
pub fn parse_hotkey(spec: &str) -> Result<HotKey> {
    let mut mods = Modifiers::empty();
    let mut code: Option<Code> = None;

    for raw in spec.split('+') {
        let token = raw.trim().to_ascii_uppercase();
        match token.as_str() {
            "CTRL" | "CONTROL" => mods |= Modifiers::CONTROL,
            "SHIFT" => mods |= Modifiers::SHIFT,
            "ALT" => mods |= Modifiers::ALT,
            "WIN" | "SUPER" | "META" => mods |= Modifiers::SUPER,
            key => {
                code = Some(parse_key_code(key)?);
            }
        }
    }

    let key_code = code.ok_or_else(|| anyhow!("missing key in hotkey '{spec}'"))?;
    let opt_mods = if mods.is_empty() { None } else { Some(mods) };
    Ok(HotKey::new(opt_mods, key_code))
}

fn parse_key_code(key: &str) -> Result<Code> {
    let code = match key {
        "A" => Code::KeyA,
        "B" => Code::KeyB,
        "C" => Code::KeyC,
        "D" => Code::KeyD,
        "E" => Code::KeyE,
        "F" => Code::KeyF,
        "G" => Code::KeyG,
        "H" => Code::KeyH,
        "I" => Code::KeyI,
        "J" => Code::KeyJ,
        "K" => Code::KeyK,
        "L" => Code::KeyL,
        "M" => Code::KeyM,
        "N" => Code::KeyN,
        "O" => Code::KeyO,
        "P" => Code::KeyP,
        "Q" => Code::KeyQ,
        "R" => Code::KeyR,
        "S" => Code::KeyS,
        "T" => Code::KeyT,
        "U" => Code::KeyU,
        "V" => Code::KeyV,
        "W" => Code::KeyW,
        "X" => Code::KeyX,
        "Y" => Code::KeyY,
        "Z" => Code::KeyZ,
        "0" => Code::Digit0,
        "1" => Code::Digit1,
        "2" => Code::Digit2,
        "3" => Code::Digit3,
        "4" => Code::Digit4,
        "5" => Code::Digit5,
        "6" => Code::Digit6,
        "7" => Code::Digit7,
        "8" => Code::Digit8,
        "9" => Code::Digit9,
        "F1" => Code::F1,
        "F2" => Code::F2,
        "F3" => Code::F3,
        "F4" => Code::F4,
        "F5" => Code::F5,
        "F6" => Code::F6,
        "F7" => Code::F7,
        "F8" => Code::F8,
        "F9" => Code::F9,
        "F10" => Code::F10,
        "F11" => Code::F11,
        "F12" => Code::F12,
        "SPACE" => Code::Space,
        _ => return Err(anyhow!("unsupported hotkey key '{key}'")),
    };
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_hotkey_strings() {
        assert!(parse_hotkey("Ctrl+Shift+R").is_ok());
        assert!(parse_hotkey("Alt+F9").is_ok());
        assert!(parse_hotkey("Ctrl+Shift+InvalidKey").is_err());
    }
}
