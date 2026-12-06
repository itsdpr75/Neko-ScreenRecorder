// Compila la interfaz. `ui/main.slint` importa el resto de archivos
// (common, main-controls, settings-panel, recordings-panel, cards), así que
// slint-build empaqueta todos ellos en un único binario.
//
// Además:
//   - genera `ui/text_gen.slint` a partir de `locales/keys.txt` (un accesor por
//     clave de traducción, en el mismo orden que el módulo `i18n`);
//   - incrusta el icono `setup/assets/neko.ico` en el ejecutable con windres;
//   - copia `ffmpeg.exe` y `ffprobe.exe` al lado del ejecutable compilado
//     (`target\release\` o `target\debug\`), de forma que la carpeta sea portable:
//     la app usa primero esos binarios y solo recurre al PATH si faltan.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    generate_text_slint();
    println!("cargo:rerun-if-changed=locales/keys.txt");

    slint_build::compile("ui/main.slint").expect("No se pudo compilar la interfaz Slint");

    // Se ejecuta cuando cambia algo de la interfaz o este archivo (no en cada
    // compilación: eso obligaría a recompilar el crate entero). Si los
    // binarios desaparecen de `target\`, basta con tocar este archivo.
    println!("cargo:rerun-if-changed=build.rs");

    embed_icon();
    copy_tools();
}

/// Genera `ui/text_gen.slint`: el global `T` con `s[i]` para cada clave.
fn generate_text_slint() {
    let keys: Vec<&str> = include_str!("locales/keys.txt")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();

    let mut out = String::from(
        "// ARCHIVO GENERADO por build.rs a partir de locales/keys.txt.\n\
         // No editar a mano: los cambios se pierden en la siguiente compilación.\n\
         export global Tr {\n    in-out property <[string]> s: [",
    );
    for i in 0..keys.len() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str("\"\"");
    }
    out.push_str("];\n");
    for (i, key) in keys.iter().enumerate() {
        out.push_str(&format!("    out property <string> {key}: s[{i}];\n"));
    }
    out.push_str("}\n");

    let path = Path::new("ui").join("text_gen.slint");
    let changed = std::fs::read_to_string(&path)
        .map(|old| old != out)
        .unwrap_or(true);
    if changed {
        if let Err(e) = std::fs::write(&path, out) {
            println!("cargo:warning=No se pudo generar ui/text_gen.slint: {e}");
        }
    }
}

/// Icono del ejecutable y de la ventana (Explorador, barra de tareas, Alt+Tab).
fn embed_icon() {
    let out_dir = match std::env::var("OUT_DIR") {
        Ok(v) => PathBuf::from(v),
        Err(_) => return,
    };
    let obj = out_dir.join("neko_icon.o");
    let rc = Path::new("resources").join("app.rc");
    if !rc.is_file() {
        return;
    }
    println!("cargo:rerun-if-changed=resources/app.rc");
    println!("cargo:rerun-if-changed=setup/assets/neko.ico");

    let mut windres = None;
    for candidate in [
        "windres",
        r"C:\TDM-GCC-64\bin\windres.exe",
        r"C:\msys64\mingw64\bin\windres.exe",
    ] {
        let ok = Command::new(candidate).arg("--version").output().is_ok();
        if ok {
            windres = Some(candidate.to_string());
            break;
        }
    }
    let Some(windres) = windres else {
        println!(
            "cargo:warning=No se encontró windres (MinGW); el .exe se compila sin icono propio."
        );
        return;
    };

    let status = Command::new(windres)
        .args(["-F", "pe-x86-64", "-O", "coff", "-o"])
        .arg(&obj)
        .arg(&rc)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg={}", obj.display());
        }
        _ => println!("cargo:warning=windres no pudo compilar resources/app.rc"),
    }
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
