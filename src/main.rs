// Neko ScreenRecorder — grabador ligero de pantalla para Windows.
// Captura: DXGI Desktop Duplication. Codificación: NVENC (AV1/H.264/HEVC) vía FFmpeg.

// La app se compila como aplicación de ventana (sin consola negra).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod config;
mod convert;
mod encoder;
mod ffmpeg;
mod hotkeys;
mod i18n;
mod library;
mod ui;
mod window;

slint::include_modules!();

use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::Result;

use config::Config;
use encoder::Recorder;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Modo consola: se engancha a la terminal del padre para imprimir informes.
    if !args.is_empty() {
        attach_console();
    }

    match args.first().map(String::as_str) {
        Some("--selftest") => {
            let secs = args
                .get(1)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(10);
            selftest(secs)
        }
        Some("--print-cmd") => {
            let cfg = Config::load()?;
            print_commands(&cfg, args.get(1).and_then(|s| s.parse::<u32>().ok()));
            Ok(())
        }
        Some("--help") | Some("-h") => {
            print_help();
            Ok(())
        }
        Some("--i18n-check") => check_i18n(),
        Some(other) => {
            eprintln!("Argumento desconocido: {other}");
            print_help();
            Ok(())
        }
        None => {
            let cfg = Config::load()?;
            ui::run(cfg)
        }
    }
}

/// Comprueba que todos los idiomas tengan todas las claves (diagnóstico interno).
fn check_i18n() -> Result<()> {
    let total = i18n::keys().count();
    println!("Idiomas: {} · claves: {total}", i18n::LOCALES.len());
    let missing = i18n::missing_keys();
    for (code, keys) in &missing {
        println!("  {code}: faltan {} -> {}", keys.len(), keys.join(", "));
    }
    if missing.is_empty() {
        println!("Todas las claves están traducidas.");
    } else {
        std::process::exit(1);
    }
    Ok(())
}

fn print_help() {
    println!("Neko ScreenRecorder");
    println!("  (sin argumentos)        Abre la interfaz");
    println!("  --selftest [segundos]   Grabación de prueba sin interfaz (por defecto 10 s)");
    println!("  --print-cmd [fps]       Imprime el comando FFmpeg generado");
}

/// Engancha stdout/stderr a la consola del proceso padre (necesario en modo GUI).
fn attach_console() {
    unsafe {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

/// Grabación de prueba: arranca, graba N segundos, se detiene y verifica el archivo
/// con ffprobe. También mide cuánto tarda la parada (requisito: < 2 s).
fn selftest(secs: u64) -> Result<()> {
    let cfg = Config::load()?;
    println!("=== Neko ScreenRecorder · prueba automática ===");
    println!(
        "Ajustes: {}x{} @ {} fps · {} · {} · {}",
        cfg.width,
        cfg.height,
        cfg.fps,
        cfg.codec.label(),
        cfg.container.extension().to_uppercase(),
        match cfg.rate_mode {
            config::RateMode::Bitrate => format!("{} Mbps", cfg.bitrate_mbps),
            config::RateMode::Cq => format!("CQ {}", cfg.cq),
        }
    );

    let rec = Recorder::start(&cfg)?;
    let out = rec.output.clone();
    println!("Grabando en: {}", out.display());

    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_secs(1));
        let s = rec.snapshot();
        let elapsed = s.elapsed_ms as f64 / 1000.0;
        let fps = if elapsed > 0.0 {
            s.frames as f64 / elapsed
        } else {
            0.0
        };
        println!(
            "  t={:>4.1}s  fps={:>5.1}  dxgi={:<5} enc={:<5} drop={:<4} cur={:<5} size={:>7.1} MB",
            started.elapsed().as_secs_f64(),
            fps,
            s.captured,
            s.frames,
            s.dropped,
            s.cursor,
            s.size_bytes as f64 / 1_000_000.0
        );
        if let Some(note) = s.note {
            println!("            aviso: {note}");
        }
    }

    let last = rec.snapshot();
    let stop_time = rec.stop();
    println!(
        "--- Frames ---\nDXGI: {}  ·  codificados: {}  ·  descartados: {}  ·  con cursor: {}",
        last.captured, last.frames, last.dropped, last.cursor
    );

    // El hilo ya terminó: el estado final está en el Shared, pero el Recorder se consumió,
    // así que se lee el archivo del disco.
    let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
    println!("--- Parada ---");
    println!("Tiempo de parada (cerrar pipe + MKV): {:.3} s", stop_time.as_secs_f64());
    println!("Tamaño final: {:.2} MB", size as f64 / 1_000_000.0);

    if size < 4096 {
        println!("FALLO: el archivo es demasiado pequeño o no existe.");
        return Ok(());
    }

    println!("--- Verificación con ffprobe ---");
    match Command::new(ffmpeg::ffprobe())
        .args([
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,width,height,r_frame_rate,pix_fmt:format=format_name,duration,size",
            "-of",
            "default=noprint_wrappers=1",
            &out.to_string_lossy().to_string(),
        ])
        .output()
    {
        Ok(o) => {
            print!("{}", String::from_utf8_lossy(&o.stdout));
            let err = String::from_utf8_lossy(&o.stderr);
            if !err.trim().is_empty() {
                println!("stderr: {err}");
            }
        }
        Err(e) => println!("No se pudo ejecutar ffprobe: {e}"),
    }
    println!("Archivo: {}", out.display());
    Ok(())
}

/// Imprime los comandos FFmpeg generados para verificar los flags (1080p60 y 20 fps).
fn print_commands(cfg: &Config, fps_override: Option<u32>) {
    let audio = encoder::AudioSelection::default();
    let out = std::path::Path::new("salida.mkv");
    let mut variants = vec![cfg.fps];
    if let Some(fps) = fps_override {
        variants = vec![fps];
    } else {
        for extra in [60u32, 20u32] {
            if !variants.contains(&extra) {
                variants.push(extra);
            }
        }
    }

    for fps in variants {
        let mut c = cfg.clone();
        c.fps = fps;
        c.width = 1920;
        c.height = 1080;
        let (program, args) = encoder::build_command(&c, out, 1920, 1080, &audio);
        println!("# 1920x1080 @ {fps} fps");
        println!("{}", encoder::command_line(&program, &args));
        println!();
    }
}
