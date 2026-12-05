// Dónde están `ffmpeg` y `ffprobe`.
//
// Se busca primero junto al ejecutable del programa, porque la versión portable
// y el instalador llevan los dos .exe al lado de `neko-screen-recorder.exe`.
// Si no están ahí, se usa el nombre a secas y Windows los resuelve en el PATH
// (instalación clásica de FFmpeg). El resultado se calcula una sola vez.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static FFMPEG: OnceLock<PathBuf> = OnceLock::new();
static FFPROBE: OnceLock<PathBuf> = OnceLock::new();

/// Ruta de `ffmpeg` (local al programa si existe; si no, `ffmpeg` del PATH).
pub fn ffmpeg() -> &'static Path {
    FFMPEG.get_or_init(|| resolve("ffmpeg"))
}

/// Ruta de `ffprobe` (local al programa si existe; si no, `ffprobe` del PATH).
pub fn ffprobe() -> &'static Path {
    FFPROBE.get_or_init(|| resolve("ffprobe"))
}

/// Texto para los mensajes de error, indicando dónde se busca.
pub fn hint() -> &'static str {
    "pon ffmpeg.exe y ffprobe.exe junto a neko-screen-recorder.exe o instálalos en el PATH"
}

fn resolve(stem: &str) -> PathBuf {
    let file = if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    };

    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        // Al lado del .exe y, por si acaso, en un subdirectorio `bin`.
        for candidate in [dir.join(&file), dir.join("bin").join(&file)] {
            if candidate.is_file() {
                return candidate;
            }
        }
    }

    // Sin copia local: el PATH del sistema decide.
    PathBuf::from(file)
}
