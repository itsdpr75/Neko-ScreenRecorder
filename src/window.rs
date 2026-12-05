// Enumeración y seguimiento de ventanas de nivel superior.
//
// Todo lo que necesita saber de una ventana para grabarla vive aquí: qué ventanas
// se pueden elegir (visibles, con título, sin ventanas de herramientas), cuál es su
// rectángulo REAL en pantalla (DWM, sin el borde invisible de Windows 10/11) y si
// sigue viva o está minimizada.

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongW, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOOLWINDOW,
};

/// Ventana que el usuario puede elegir en el selector.
#[derive(Clone, Debug)]
pub struct WindowInfo {
    /// HWND como entero (se guarda en config.toml).
    pub handle: isize,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowState {
    /// Existe y se puede capturar.
    Alive,
    /// Existe pero está minimizada: no hay píxeles que capturar.
    Minimized,
    /// Se cerró.
    Gone,
}

/// Rectángulo en coordenadas de escritorio (píxeles físicos).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// Intersección con otro rectángulo. `None` si no se tocan.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = (self.left + self.width as i32).min(other.left + other.width as i32);
        let bottom = (self.top + self.height as i32).min(other.top + other.height as i32);
        if right <= left || bottom <= top {
            return None;
        }
        Some(Rect {
            left,
            top,
            width: (right - left) as u32,
            height: (bottom - top) as u32,
        })
    }
}

/// Lista de ventanas elegibles. Excluye la propia app (`own_pid`), las ocultas,
/// las de herramientas (sin botón en la barra) y las que miden menos de 80x80.
pub fn list(own_pid: u32) -> Vec<WindowInfo> {
    let mut found: Vec<WindowInfo> = Vec::new();
    let mut ctx = (&mut found, own_pid);

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }

    found.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    found
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut (&mut Vec<WindowInfo>, u32));
    let (out, own_pid) = (&mut *ctx.0, ctx.1);

    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }
    // Ventanas de herramientas (paletas, barras flotantes) fuera.
    if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
        return BOOL(1);
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == own_pid {
        return BOOL(1);
    }
    let Some(title) = title_of(hwnd) else {
        return BOOL(1);
    };
    let Some(rect) = frame_rect(hwnd) else {
        return BOOL(1);
    };
    if rect.width < 80 || rect.height < 80 {
        return BOOL(1);
    }
    out.push(WindowInfo {
        handle: hwnd.0 as isize,
        title,
    });
    BOOL(1)
}

fn title_of(hwnd: HWND) -> Option<String> {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let written = GetWindowTextW(hwnd, &mut buf);
        if written <= 0 {
            return None;
        }
        let title = String::from_utf16_lossy(&buf[..written as usize]);
        let title = title.trim().to_string();
        if title.is_empty() {
            None
        } else {
            Some(title)
        }
    }
}

/// Rectángulo real de la ventana en pantalla.
///
/// `GetWindowRect` incluye en Windows 10/11 unos pocos píxeles de borde invisible
/// que sí se ven en la captura: se prefieren los límites extendidos de DWM, que
/// coinciden con lo que el compositor pinta de verdad.
pub fn frame_rect(hwnd: HWND) -> Option<Rect> {
    unsafe {
        let mut rect = RECT::default();
        let ok = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rect as *mut RECT as *mut std::ffi::c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !ok {
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return None;
            }
        }
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        Some(Rect {
            left: rect.left,
            top: rect.top,
            width: width as u32,
            height: height as u32,
        })
    }
}

pub fn hwnd_from_i64(handle: i64) -> HWND {
    HWND(handle as usize as *mut std::ffi::c_void)
}

pub fn rect_of(handle: i64) -> Option<Rect> {
    frame_rect(hwnd_from_i64(handle))
}

/// ¿La ventana sigue existiendo y es capturable?
pub fn state(handle: i64) -> WindowState {
    let hwnd = hwnd_from_i64(handle);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return WindowState::Gone;
        }
        if IsIconic(hwnd).as_bool() {
            return WindowState::Minimized;
        }
    }
    WindowState::Alive
}

/// Coloca al frente la ventana PROPIA con ese título exacto.
///
/// Slint crea el overlay como una segunda ventana, pero en el backend de winit no
/// siempre queda por encima de otras aplicaciones: aquí se fuerza con Win32, que es
/// lo único que garantiza que el selector de región se vea sobre todo lo demás.
pub fn force_front(title: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, SetForegroundWindow, SetWindowPos, HWND_TOPMOST, SWP_NOMOVE,
        SWP_NOSIZE, SWP_SHOWWINDOW,
    };

    let mut hits: Vec<HWND> = Vec::new();
    let mut ctx = (&mut hits, std::process::id(), title);
    unsafe {
        let _ = EnumWindows(Some(front_proc), LPARAM(&mut ctx as *mut _ as isize));
        for hwnd in &hits {
            let _ = SetWindowPos(
                *hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(*hwnd);
        }
    }
}

unsafe extern "system" fn front_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut (&mut Vec<HWND>, u32, &str));
    let (out, own_pid, want) = (&mut *ctx.0, ctx.1, ctx.2);

    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != own_pid {
        return BOOL(1);
    }
    if let Some(title) = title_of(hwnd) {
        if title == want {
            out.push(hwnd);
        }
    }
    BOOL(1)
}

/// Comprueba que la ventana guardada en la configuración exista todavía.
pub fn ensure_alive(handle: i64, title: &str) -> anyhow::Result<()> {
    match state(handle) {
        WindowState::Gone => anyhow::bail!(
            "La ventana '{}' ya no existe; elige otra en Ajustes",
            if title.is_empty() { "(sin título)" } else { title }
        ),
        _ => Ok(()),
    }
}
