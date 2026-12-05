// Atajos de teclado globales.
//
// Se consulta `GetAsyncKeyState` desde un hilo ligero cada 20 ms. Es más simple y
// robusto que `RegisterHotKey` (no requiere bomba de mensajes ni pelea con otros
// programas por el mismo atajo) y el coste es despreciable.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    ToggleRecord,
    TogglePause,
}

/// Códigos de tecla configurados (record, pausa). Se pueden cambiar en caliente.
pub type KeyCodes = Arc<Mutex<(u8, u8)>>;

/// Traduce "F9", "A", "5"... al código virtual de Windows.
pub fn vk_from_name(name: &str) -> Option<u8> {
    let n = name.trim().to_uppercase();
    if n.is_empty() {
        return None;
    }
    // F1..F24 -> 0x70..0x87
    if let Some(rest) = n.strip_prefix('F') {
        if let Ok(num) = rest.parse::<u8>() {
            if (1..=24).contains(&num) {
                return Some(0x70 + num - 1);
            }
        }
    }
    let mut chars = n.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_alphabetic() {
            return Some(c as u8); // 'A'..'Z' coincide con VK
        }
        if c.is_ascii_digit() {
            return Some(c as u8); // '0'..'9' coincide con VK
        }
    }
    match n.as_str() {
        "SPACE" | "ESPACIO" => Some(0x20),
        "TAB" => Some(0x09),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        "INSERT" => Some(0x2D),
        "DELETE" | "SUPR" => Some(0x2E),
        "SCROLL" | "SCROLLLOCK" => Some(0x91),
        "PAUSE" => Some(0x13),
        "NUM0" | "NUMPAD0" => Some(0x60),
        "NUMPAD1" => Some(0x61),
        "NUMPAD2" => Some(0x62),
        "NUMPAD3" => Some(0x63),
        "NUMPAD4" => Some(0x64),
        "NUMPAD5" => Some(0x65),
        "NUMPAD6" => Some(0x66),
        "NUMPAD7" => Some(0x67),
        "NUMPAD8" => Some(0x68),
        "NUMPAD9" => Some(0x69),
        _ => None,
    }
}

fn is_down(vk: u8) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// Arranca el hilo detector. Cada pulsación se envía por el canal.
pub fn spawn(keys: KeyCodes, tx: Sender<Action>) {
    thread::Builder::new()
        .name("neko-hotkeys".into())
        .spawn(move || {
            let mut prev_record = false;
            let mut prev_pause = false;
            loop {
                let (record_vk, pause_vk) = {
                    let guard = keys.lock().unwrap();
                    *guard
                };

                let record_down = record_vk != 0 && is_down(record_vk);
                let pause_down = pause_vk != 0 && is_down(pause_vk);

                // Flanco de bajada -> se dispara una sola vez por pulsación.
                if record_down && !prev_record {
                    let _ = tx.send(Action::ToggleRecord);
                }
                if pause_down && !prev_pause {
                    let _ = tx.send(Action::TogglePause);
                }
                prev_record = record_down;
                prev_pause = pause_down;

                thread::sleep(Duration::from_millis(20));
            }
        })
        .ok();
}
