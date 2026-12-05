// Compila la interfaz. `ui/main.slint` importa el resto de archivos
// (common, main-controls, settings-panel, recordings-panel, cards), así que
// slint-build empaqueta todos ellos en un único binario.
//
// Además copia `ffmpeg.exe` y `ffprobe.exe` al lado del ejecutable compilado
// (`target\release\` o `target\debug\`), de forma que la carpeta sea portable:
// la app usa primero esos binarios y solo recurre al PATH si faltan.

use std::path::{Path, PathBuf};

fn main() {
    slint_build::compile("ui/main.slint").expect("No se pudo compilar la interfaz Slint");

    // Se ejecuta cuando cambia algo de la interfaz o este archivo (no en cada
    // compilación: eso obligaría a recompilar el crate entero). Si los
    // binarios desaparecen de `target\`, basta con tocar este archivo.
    println!("cargo:rerun-if-changed=build.rs");

    copy_tools();
}

const TOOLS: [&str; 2] = ["ffmpeg.exe", "ffprobe.exe"];

fn copy_tools() {
    let Ok(out_dir) = std::env::var("OUT_DIR") else {
        return;
    };
    // OUT_DIR = <target>\<perfil>\build\<paquete>-<hash>\out  ->  <target>\<perfil>
    let Some(profile_dir) = Path::new(&out_dir).ancestors().nth(3).map(Path::to_path_buf) else {
        return;
    };

    let Some(source_dir) = find_source_dir() else {
        println!(
            "cargo:warning=No se encontró 'ffmpeg.exe'/'ffprobe.exe' en el sistema; \
             la app usará el FFmpeg del PATH. Indica la carpeta con NEKO_FFMPEG_DIR."
        );
        return;
    };

    for tool in TOOLS {
        let from = source_dir.join(tool);
        let to = profile_dir.join(tool);
        if up_to_date(&from, &to) {
            continue;
        }
        match std::fs::copy(&from, &to) {
            Ok(_) => println!("cargo:warning={tool} copiado a {}", profile_dir.display()),
            Err(e) => println!(
                "cargo:warning=No se pudo copiar '{tool}' a {}: {e}",
                profile_dir.display()
            ),
        }
    }
}

/// Carpeta con los binarios: `NEKO_FFMPEG_DIR`, luego el PATH y, por último,
/// las ubicaciones típicas de una instalación manual o de winget.
fn find_source_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NEKO_FFMPEG_DIR") {
        let dir = PathBuf::from(dir);
        if has_tools(&dir) {
            return Some(dir);
        }
    }

    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if has_tools(&dir) {
            return Some(dir);
        }
    }

    let fallbacks = [
        r"C:\Program Files\ffmpeg\bin",
        r"C:\Program Files (x86)\ffmpeg\bin",
        r"C:\ffmpeg\bin",
    ];
    fallbacks
        .iter()
        .map(PathBuf::from)
        .find(|dir| has_tools(dir))
}

fn has_tools(dir: &Path) -> bool {
    TOOLS.iter().all(|tool| dir.join(tool).is_file())
}

/// Evita copiar 300 MB en cada compilación: si el destino existe y tiene el
/// mismo tamaño, se deja como está.
fn up_to_date(from: &Path, to: &Path) -> bool {
    let (Ok(src), Ok(dst)) = (std::fs::metadata(from), std::fs::metadata(to)) else {
        return false;
    };
    src.len() == dst.len()
}
