// Configuración persistente de Neko ScreenRecorder.
// Se guarda en %APPDATA%\NekoScreenRecorder\config.toml

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const APP_DIR_NAME: &str = "NekoScreenRecorder";
pub const CONFIG_FILE: &str = "config.toml";

/// Presets de FPS que se muestran en la interfaz (el índice 13 = "Personalizado").
pub const FPS_PRESETS: &[u32] = &[120, 90, 75, 60, 50, 45, 30, 25, 24, 20, 15, 12, 8];
/// Presets de resolución (índice 5 = "Personalizado").
pub const RES_PRESETS: &[(u32, u32)] = &[
    (3840, 2160),
    (2560, 1440),
    (1920, 1080),
    (1600, 900),
    (1280, 720),
];
/// Presets de bitrate en Mbps (índice 4 = "Personalizado").
pub const BITRATE_PRESETS: &[u32] = &[15, 25, 40, 80];

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    Av1,
    H264,
    Hevc,
}

impl Codec {
    /// Nombre del encoder de FFmpeg que se usará de verdad en esta máquina
    /// (NVENC, AMF, QSV o, si no hay GPU compatible, el de CPU).
    pub fn encoder(&self) -> &'static str {
        crate::encoder::hw::best(crate::encoder::hw::candidates(*self))
    }

    pub fn label(&self) -> String {
        match self {
            Codec::Av1 => format!("AV1 ({})", self.encoder()),
            Codec::H264 => format!("H.264 ({})", self.encoder()),
            Codec::Hevc => format!("HEVC ({})", self.encoder()),
        }
    }

    pub fn from_index(i: i32) -> Codec {
        match i {
            1 => Codec::H264,
            2 => Codec::Hevc,
            _ => Codec::Av1,
        }
    }

    pub fn index(&self) -> i32 {
        match self {
            Codec::Av1 => 0,
            Codec::H264 => 1,
            Codec::Hevc => 2,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Container {
    Mkv,
    Mp4,
    Webm,
}

impl Container {
    pub fn extension(&self) -> &'static str {
        match self {
            Container::Mkv => "mkv",
            Container::Mp4 => "mp4",
            Container::Webm => "webm",
        }
    }

    /// Nombre del muxer de FFmpeg (`-f`).
    pub fn format_name(&self) -> &'static str {
        match self {
            Container::Mkv => "matroska",
            Container::Mp4 => "mp4",
            Container::Webm => "webm",
        }
    }

    pub fn from_index(i: i32) -> Container {
        match i {
            1 => Container::Mp4,
            2 => Container::Webm,
            _ => Container::Mkv,
        }
    }

    pub fn index(&self) -> i32 {
        match self {
            Container::Mkv => 0,
            Container::Mp4 => 1,
            Container::Webm => 2,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CaptureSource {
    /// Monitor completo (comportamiento histórico).
    #[default]
    Full,
    /// Rectángulo fijo de la pantalla.
    Region,
    /// Ventana concreta, siguiendo su posición y tamaño.
    Window,
}

impl CaptureSource {
    pub fn from_index(i: i32) -> CaptureSource {
        match i {
            1 => CaptureSource::Region,
            2 => CaptureSource::Window,
            _ => CaptureSource::Full,
        }
    }

    pub fn index(&self) -> i32 {
        match self {
            CaptureSource::Full => 0,
            CaptureSource::Region => 1,
            CaptureSource::Window => 2,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RateMode {
    Bitrate,
    Cq,
}

fn default_output_dir() -> String {
    let base = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".to_string());
    format!("{base}\\Videos\\{APP_DIR_NAME}")
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fps: 60,
            width: 1920,
            height: 1080,
            codec: Codec::Av1,
            container: Container::Mkv,
            rate_mode: RateMode::Bitrate,
            bitrate_mbps: 40,
            cq: 24,
            preset: "p7".to_string(),
            monitor: 0,
            output_dir: default_output_dir(),
            capture_audio_desktop: false,
            capture_audio_mic: false,
            desktop_audio_device: String::new(),
            mic_audio_device: String::new(),
            hotkey_record: "F9".to_string(),
            hotkey_pause: "F10".to_string(),
            record_cursor: true,
            use_system_accent: true,
            accent_color: "#ff7a45".to_string(),
            capture_source: CaptureSource::Full,
            region: None,
            window_handle: 0,
            window_title: String::new(),
            language: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Config {
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    pub container: Container,
    pub rate_mode: RateMode,
    pub bitrate_mbps: u32,
    pub cq: u32,
    pub preset: String,
    pub monitor: u32,
    pub output_dir: String,
    pub capture_audio_desktop: bool,
    pub capture_audio_mic: bool,
    pub desktop_audio_device: String,
    pub mic_audio_device: String,
    pub hotkey_record: String,
    pub hotkey_pause: String,
    /// Componer el cursor del ratón sobre los frames (DXGI no lo incluye).
    pub record_cursor: bool,
    pub use_system_accent: bool,
    pub accent_color: String,
    /// Fuente de captura: pantalla completa, región o ventana.
    pub capture_source: CaptureSource,
    /// Región elegida en coordenadas de escritorio: [x, y, ancho, alto].
    pub region: Option<[i32; 4]>,
    /// HWND de la ventana a seguir (0 = ninguna).
    pub window_handle: i64,
    /// Título de la ventana, para mostrarlo en la interfaz y validarlo al arrancar.
    pub window_title: String,
    /// Idioma de la interfaz (`es`, `pt`, `zh-hans`...). Vacío = idioma de Windows.
    pub language: String,
}

impl Config {
    /// Carpeta `%APPDATA%\NekoScreenRecorder`.
    pub fn config_dir() -> PathBuf {
        match std::env::var("APPDATA") {
            Ok(v) => Path::new(&v).join(APP_DIR_NAME),
            Err(_) => Path::new(".").join(APP_DIR_NAME),
        }
    }

    /// Ruta completa del config.toml.
    pub fn config_path() -> PathBuf {
        Self::config_dir().join(CONFIG_FILE)
    }

    /// Carga la configuración. Si no existe la crea con los valores por defecto.
    pub fn load() -> Result<Config> {
        let path = Self::config_path();
        if !path.exists() {
            let cfg = Config::default();
            cfg.save()?;
            return Ok(cfg);
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("No se pudo leer {}", path.display()))?;
        let cfg: Config = toml::from_str(&text)
            .with_context(|| format!("config.toml inválido: {}", path.display()))?;
        Ok(cfg)
    }

    /// Persiste la configuración en disco.
    pub fn save(&self) -> Result<()> {
        let dir = Self::config_dir();
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("No se pudo crear {}", dir.display()))?;
        let text = toml::to_string_pretty(self).context("No se pudo serializar la configuración")?;
        std::fs::write(Self::config_path(), text).context("No se pudo escribir config.toml")?;
        Ok(())
    }

    /// Comprueba que la combinación de ajustes sea válida.
    pub fn validate(&self) -> Result<()> {
        if self.fps < 1 || self.fps > 240 {
            bail!(crate::i18n::tf("err_fps_range", &[&self.fps.to_string()]));
        }
        if self.width < 16 || self.height < 16 || self.width > 7680 || self.height > 4320 {
            bail!(crate::i18n::tf(
                "err_res_range",
                &[&self.width.to_string(), &self.height.to_string()]
            ));
        }
        if self.width % 2 != 0 || self.height % 2 != 0 {
            bail!(crate::i18n::tf(
                "err_res_even",
                &[&self.width.to_string(), &self.height.to_string()]
            ));
        }
        if self.rate_mode == RateMode::Bitrate && (self.bitrate_mbps < 1 || self.bitrate_mbps > 200)
        {
            bail!(crate::i18n::t("err_bitrate_range"));
        }
        if self.rate_mode == RateMode::Cq && (self.cq < 1 || self.cq > 51) {
            bail!(crate::i18n::t("err_cq_range"));
        }
        if self.capture_source == CaptureSource::Region {
            match self.region {
                None => bail!(crate::i18n::t("err_region_missing")),
                Some([_, _, w, h]) if w < 16 || h < 16 => {
                    bail!(crate::i18n::tf(
                        "err_region_small",
                        &[&w.to_string(), &h.to_string()]
                    ))
                }
                Some(_) => {}
            }
        }
        if self.capture_source == CaptureSource::Window && self.window_handle == 0 {
            bail!(crate::i18n::t("err_window_missing"));
        }
        if self.preset != "p6" && self.preset != "p7" {
            bail!("Preset NVENC no válido: {} (usa p6 o p7)", self.preset);
        }
        if self.container == Container::Webm && self.codec == Codec::H264 {
            bail!(crate::i18n::t("err_webm_h264"));
        }
        if crate::hotkeys::vk_from_name(&self.hotkey_record).is_none() {
            bail!(crate::i18n::tf("err_hotkey_invalid", &[&self.hotkey_record]));
        }
        if crate::hotkeys::vk_from_name(&self.hotkey_pause).is_none() {
            bail!(crate::i18n::tf("err_hotkey_invalid", &[&self.hotkey_pause]));
        }
        Ok(())
    }

    /// Carpeta de salida con variables de entorno expandidas.
    pub fn resolved_output_dir(&self) -> PathBuf {
        PathBuf::from(expand_env_vars(&self.output_dir))
    }

    /// Crea la carpeta de salida y devuelve la ruta del archivo (neko_FECHA_HORA.ext).
    pub fn output_path(&self) -> Result<PathBuf> {
        let dir = self.resolved_output_dir();
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("No se pudo crear la carpeta {}", dir.display()))?;
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        Ok(dir.join(format!("neko_{}.{}", stamp, self.container.extension())))
    }

    /// Color de acento efectivo (sistema si está disponible).
    pub fn accent(&self) -> String {
        if self.use_system_accent {
            if let Some(hex) = system_accent_hex() {
                return hex;
            }
        }
        self.accent_color.clone()
    }
}

/// Expande `%VAR%` en una ruta (estilo Windows).
fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(val) => out.push_str(&val),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Lee `HKCU\Software\Microsoft\Windows\DWM\AccentColor` y lo convierte a "#RRGGBB".
/// El valor DWORD llega como 0xAABBGGRR.
pub fn system_accent_hex() -> Option<String> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    unsafe {
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\DWM"),
            w!("AccentColor"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut std::ffi::c_void),
            Some(&mut size),
        );
        if status.is_err() {
            return None;
        }
        let r = (data & 0xFF) as u8;
        let g = ((data >> 8) & 0xFF) as u8;
        let b = ((data >> 16) & 0xFF) as u8;
        Some(format!("#{:02x}{:02x}{:02x}", r, g, b))
    }
}
