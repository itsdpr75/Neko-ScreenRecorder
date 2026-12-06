// Biblioteca de grabaciones: escanea la carpeta de salida y describe cada vídeo.
//
// Nada se recalcula sin necesidad: `ffprobe` solo se ejecuta cuando el archivo es
// nuevo o cambió (se compara ruta + fecha de modificación + tamaño) y las miniaturas
// se guardan en %APPDATA%\NekoScreenRecorder\thumbs. Abrir el panel es instantáneo
// incluso con decenas de vídeos.
//
// Todo se lanza con CREATE_NO_WINDOW: la app no parpadea ventanas negras.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const THUMB_WIDTH: u32 = 320;
/// Extensiones que se consideran grabaciones.
const EXTENSIONS: &[&str] = &["mkv", "mp4", "webm", "mov", "avi", "ts"];

/// Datos técnicos extraídos con `ffprobe`.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Meta {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub video_codec: String,
    pub audio_codec: Option<String>,
    pub size_bytes: u64,
    pub bitrate_kbps: u64,
    /// Nombre del contenedor según ffprobe ("matroska,webm", "mov,mp4,...").
    pub format: String,
}

/// Una tarjeta del panel.
#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub meta: Meta,
    pub thumb: Option<PathBuf>,
}

impl Entry {
    pub fn extension(&self) -> String {
        self.path
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or("")
            .to_uppercase()
    }

    /// "1920x1080 · 60 fps · AV1 · MKV"
    pub fn summary(&self) -> String {
        format!(
            "{}x{} · {} fps · {} · {}",
            self.meta.width,
            self.meta.height,
            format_fps(self.meta.fps),
            self.meta.video_codec.to_uppercase(),
            self.extension()
        )
    }

    /// "00:01:23 · 45.2 MB · 40.1 Mbps"
    pub fn detail(&self) -> String {
        format!(
            "{} · {:.1} MB · {:.1} Mbps",
            format_duration(self.meta.duration_ms),
            self.meta.size_bytes as f64 / 1_000_000.0,
            self.meta.bitrate_kbps as f64 / 1000.0
        )
    }
}

pub fn format_duration(ms: u64) -> String {
    let total = ms / 1000;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn format_fps(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.05 {
        format!("{:.0}", fps)
    } else {
        format!("{fps:.2}")
    }
}

/// Carpeta de miniaturas.
pub fn thumbs_dir() -> PathBuf {
    crate::config::Config::config_dir().join("thumbs")
}

fn cache_path() -> PathBuf {
    crate::config::Config::config_dir().join("library-cache.json")
}

#[derive(Serialize, Deserialize, Default)]
struct Cache {
    videos: HashMap<String, CachedVideo>,
}

#[derive(Serialize, Deserialize, Clone)]
struct CachedVideo {
    mtime: u64,
    len: u64,
    meta: Meta,
}

impl Cache {
    fn load() -> Cache {
        std::fs::read_to_string(cache_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self) {
        if let Ok(text) = serde_json::to_string(self) {
            let _ = std::fs::create_dir_all(crate::config::Config::config_dir());
            let _ = std::fs::write(cache_path(), text);
        }
    }
}

fn mtime_of(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Escanea la carpeta de salida. Los vídeos más recientes quedan primero.
pub fn scan(dir: &Path) -> Vec<Entry> {
    let mut out = Vec::new();
    let Ok(read) = std::fs::read_dir(dir) else {
        return out;
    };

    let mut cache = Cache::load();
    let mut dirty = false;

    let mut files: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .and_then(OsStr::to_str)
                    .map(|e| EXTENSIONS.contains(&e.to_lowercase().as_str()))
                    .unwrap_or(false)
        })
        .collect();
    files.sort_by_key(|p| std::cmp::Reverse(mtime_of(p)));

    for path in files {
        let key = path.to_string_lossy().to_string();
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mtime = mtime_of(&path);

        let meta = match cache.videos.get(&key) {
            Some(c) if c.len == len && c.mtime == mtime => c.meta.clone(),
            _ => match probe(&path) {
                Ok(m) => {
                    cache.videos.insert(
                        key.clone(),
                        CachedVideo {
                            mtime,
                            len,
                            meta: m.clone(),
                        },
                    );
                    dirty = true;
                    m
                }
                // Un archivo ilegible no rompe el panel: se muestra sin datos.
                Err(_) => Meta {
                    size_bytes: len,
                    ..Meta::default()
                },
            },
        };

        let thumb = thumbnail(&path, meta.duration_ms, mtime);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        out.push(Entry {
            path,
            name,
            meta,
            thumb,
        });
    }

    if dirty {
        cache.save();
    }
    out
}

/// Metadatos de un vídeo con `ffprobe -print_format json`.
pub fn probe(path: &Path) -> Result<Meta> {
    let output = Command::new(crate::ffmpeg::ffprobe())
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| {
            anyhow!(
                "{}",
                crate::i18n::tf(
                    "err_ffprobe_run",
                    &[&crate::i18n::t("ffmpeg_hint"), &e.to_string()]
                )
            )
        })?;

    if !output.status.success() {
        return Err(anyhow!(
            "{}",
            crate::i18n::tf(
                "err_ffprobe_fail",
                &[String::from_utf8_lossy(&output.stderr).trim()]
            )
        ));
    }
    let json: serde_json::Value =
        serde_json::from_slice(&output.stdout)
            .with_context(|| crate::i18n::t("err_ffprobe_json"))?;

    let mut meta = Meta {
        size_bytes: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        ..Meta::default()
    };

    if let Some(format) = json.get("format") {
        meta.duration_ms = format
            .get("duration")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<f64>().ok())
            .map(|s| (s * 1000.0) as u64)
            .unwrap_or(0);
        meta.bitrate_kbps = format
            .get("bit_rate")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<u64>().ok())
            .map(|b| b / 1000)
            .unwrap_or(0);
        meta.format = format
            .get("format_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
    }

    if let Some(streams) = json.get("streams").and_then(|v| v.as_array()) {
        for stream in streams {
            let kind = stream.get("codec_type").and_then(|v| v.as_str());
            match kind {
                Some("video") if meta.video_codec.is_empty() => {
                    meta.video_codec = stream
                        .get("codec_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("?")
                        .to_string();
                    meta.width = stream
                        .get("width")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as u32;
                    meta.height = stream
                        .get("height")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0) as u32;
                    meta.fps = stream
                        .get("r_frame_rate")
                        .and_then(|v| v.as_str())
                        .map(parse_ratio)
                        .unwrap_or(0.0);
                }
                Some("audio") => {
                    meta.audio_codec = Some(
                        stream
                            .get("codec_name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("?")
                            .to_string(),
                    );
                }
                _ => {}
            }
        }
    }

    // Un MKV en cierre puede no reportar duración: se estima con el tamaño.
    if meta.duration_ms == 0 && meta.bitrate_kbps > 0 {
        meta.duration_ms = meta.size_bytes / (meta.bitrate_kbps as u64 / 8);
    }

    Ok(meta)
}

fn parse_ratio(text: &str) -> f64 {
    match text.split_once('/') {
        Some((n, d)) => {
            let n = n.parse::<f64>().unwrap_or(0.0);
            let d = d.parse::<f64>().unwrap_or(1.0);
            if d > 0.0 {
                n / d
            } else {
                0.0
            }
        }
        None => text.parse::<f64>().unwrap_or(0.0),
    }
}

/// Hash FNV-1a de la ruta: nombre estable de la miniatura sin dependencias extra.
pub fn hash_path(path: &Path) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.to_string_lossy().as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// Miniatura en caché (PNG 320 px de ancho). Se regenera solo si falta o si el vídeo
/// es más nuevo que la imagen.
pub fn thumbnail(path: &Path, duration_ms: u64, video_mtime: u64) -> Option<PathBuf> {
    let dir = thumbs_dir();
    std::fs::create_dir_all(&dir).ok()?;
    let target = dir.join(format!("{:016x}.png", hash_path(path)));
    if let Ok(meta) = std::fs::metadata(&target) {
        let thumb_mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if target.exists() && thumb_mtime >= video_mtime {
            return Some(target);
        }
    }

    // Un segundo dentro del vídeo; en clips de menos de 2 s se toma un fotograma
    // casi inicial (pedir -ss más allá del final no produce imagen).
    let seek_ms = if duration_ms > 2200 {
        1000
    } else {
        duration_ms / 3
    };

    let status = Command::new(crate::ffmpeg::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y"])
        .args(["-ss", &format!("{:.3}", seek_ms as f64 / 1000.0)])
        .arg("-i")
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale={THUMB_WIDTH}:-2:flags=bilinear"),
        ])
        .arg(&target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .ok()?;

    if status.success() {
        Some(target)
    } else {
        None
    }
}

/// Abre el vídeo con el reproductor predeterminado del sistema.
pub fn play(path: &Path) -> Result<()> {
    shell_open(path)
}

/// Abre el Explorador con el archivo seleccionado.
pub fn reveal(path: &Path) -> Result<()> {
    let mut cmd = Command::new("explorer.exe");
    cmd.arg(format!("/select,{}", path.display()));
    // explorer devuelve 1 incluso cuando funciona: no se comprueba el estado.
    cmd.spawn().with_context(|| crate::i18n::t("err_explorer"))?;
    Ok(())
}

fn shell_open(path: &Path) -> Result<()> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb = HSTRING::from("open");
    let file = HSTRING::from(path.to_string_lossy().to_string());
    let result = unsafe {
        ShellExecuteW(
            None,
            &verb,
            &file,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW devuelve un valor > 32 si tuvo éxito.
    if result.0 as isize <= 32 {
        return Err(anyhow!(
            "{}",
            crate::i18n::tf("err_no_player", &[&path.display().to_string()])
        ));
    }
    Ok(())
}
