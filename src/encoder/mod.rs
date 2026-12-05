// Motor de grabación: comando FFmpeg + hilo de captura + tubería de frames.
//
// Diseño:
//   [hilo "neko-capture"]  DXGI -> buffer BGRA -> canal acotado (2) -> [hilo escritor] -> stdin de ffmpeg
// El canal acotado es el mecanismo de backpressure: si NVENC se atrasa, el hilo de
// captura descarta fotogramas en vez de bloquearse (mejor perder frames que congelar).
//
// Pacing: el timer NO fabrica frames. Solo decide cuándo se puede emitir el siguiente
// frame REAL capturado; si el escritorio no cambia, no se envía nada. Cada frame lleva
// el timestamp real de DXGI (LastPresentTime, mismo reloj que QPC), y FFmpeg los recibe
// con `-use_wallclock_as_timestamps 1` + `-fps_mode passthrough` para que el muxer
// interpole con tiempos reales en vez de asumir una rejilla CFR a ciegas.
// Al detener solo se cierra el pipe y se espera a que FFmpeg escriba el cierre del MKV:
// no hay post-proceso, por eso la parada es instantánea.

use crate::capture::{self, Capturer, Target};
use crate::config::{CaptureSource, Config, Container, RateMode};
use crate::ffmpeg;
use crate::window::{Rect, WindowState};
use anyhow::{anyhow, bail, Context, Result};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Espera de alta resolución: `thread::sleep` en Windows tiene granularidad de
/// ~15.6 ms, suficiente para perder fotogramas a 60 fps. Un waitable timer de alta
/// resolución (Windows 10 1803+) sincroniza los ticks con precisión de ~0.5 ms.
///
/// Solo se usa para el pacing de salida: retrasa la emisión de un frame real. Nunca
/// duplica el último frame para rellenar una rejilla fija.
struct Pacing {
    timer: Option<windows::Win32::Foundation::HANDLE>,
}

impl Pacing {
    fn new() -> Self {
        use windows::Win32::System::Threading::{
            CreateWaitableTimerExW, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
        };
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0 as u32,
            )
            .ok()
        };
        Self { timer }
    }

    fn wait_until(&self, deadline: Instant) {
        let now = Instant::now();
        let Some(remain) = deadline.checked_duration_since(now) else {
            return;
        };
        if let Some(handle) = self.timer {
            use windows::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject};
            // Valor negativo = relativo, en unidades de 100 ns.
            let due = -((remain.as_nanos() as i64) / 100).max(1);
            let ok = unsafe {
                SetWaitableTimer(handle, &due, 0, None, None, false).is_ok()
                    && WaitForSingleObject(handle, u32::MAX).0 == 0
            };
            if ok {
                return;
            }
        }
        thread::sleep(remain);
    }
}

impl Drop for Pacing {
    fn drop(&mut self) {
        if let Some(handle) = self.timer {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            }
        }
    }
}

// Fases del grabador (las lee la UI para saber qué mostrar).
pub const PHASE_IDLE: u8 = 0;
pub const PHASE_RECORDING: u8 = 1;
pub const PHASE_PAUSED: u8 = 2;
pub const PHASE_STOPPING: u8 = 3;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------------------
// Dispositivos de audio
// ---------------------------------------------------------------------------

/// Audio ya validado contra `ffmpeg -list_devices`. Vacío = sin audio.
#[derive(Default, Clone, Debug)]
pub struct AudioSelection {
    pub desktop: Option<String>,
    pub mic: Option<String>,
    pub notes: Vec<String>,
}

/// Lista los dispositivos de DirectShow que ve FFmpeg.
fn dshow_audio_devices() -> Vec<String> {
    let out = Command::new(ffmpeg::ffmpeg())
        .args([
            "-hide_banner",
            "-list_devices",
            "true",
            "-f",
            "dshow",
            "-i",
            "dummy",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let Ok(out) = out else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stderr);
    let mut devices = Vec::new();
    for line in text.lines() {
        // Formato típico: [dshow @ ...] "Micrófono (USB Audio)" (audio)
        if !line.contains("(audio)") {
            continue;
        }
        if let (Some(a), Some(b)) = (line.find('"'), line.rfind('"')) {
            if b > a + 1 {
                devices.push(line[a + 1..b].to_string());
            }
        }
    }
    devices
}

fn pick_device(devices: &[String], wanted: &str, patterns: &[&str]) -> Option<String> {
    let wanted = wanted.trim();
    if !wanted.is_empty() {
        if let Some(found) = devices.iter().find(|d| d.eq_ignore_ascii_case(wanted)) {
            return Some(found.clone());
        }
        if let Some(found) = devices
            .iter()
            .find(|d| d.to_lowercase().contains(&wanted.to_lowercase()))
        {
            return Some(found.clone());
        }
        return None;
    }
    let lower: Vec<String> = devices.iter().map(|d| d.to_lowercase()).collect();
    for pattern in patterns {
        if let Some(idx) = lower.iter().position(|d| d.contains(pattern)) {
            return Some(devices[idx].clone());
        }
    }
    None
}

/// Resuelve los dispositivos configurados y avisa (sin fallar) si no existen.
pub fn probe_audio(cfg: &Config) -> AudioSelection {
    let mut sel = AudioSelection::default();
    if !cfg.capture_audio_desktop && !cfg.capture_audio_mic {
        return sel;
    }

    let devices = dshow_audio_devices();
    if devices.is_empty() {
        sel.notes
            .push("No hay dispositivos de audio DirectShow: se graba sin sonido.".into());
        return sel;
    }

    if cfg.capture_audio_desktop {
        match pick_device(
            &devices,
            &cfg.desktop_audio_device,
            &[
                "stereo mix",
                "mezcla estéreo",
                "mezcla stereo",
                "what u hear",
                "vb-audio",
                "cable output",
                "loopback",
            ],
        ) {
            Some(name) => sel.desktop = Some(name),
            None => sel.notes.push(
                "No se encontró \"Stereo Mix\" para el audio del escritorio: se graba sin él."
                    .into(),
            ),
        }
    }

    if cfg.capture_audio_mic {
        match pick_device(&devices, &cfg.mic_audio_device, &["micrófono", "microphone", "mic"]) {
            Some(name) => {
                // Evita duplicar el mismo dispositivo dos veces.
                if sel.desktop.as_deref() != Some(name.as_str()) {
                    sel.mic = Some(name)
                }
            }
            None => sel
                .notes
                .push("No se encontró micrófono: se graba sin él.".into()),
        }
    }

    sel
}

// ---------------------------------------------------------------------------
// Construcción del comando FFmpeg
// ---------------------------------------------------------------------------

/// Genera programa + argumentos de FFmpeg para la configuración dada.
///
/// `src_w`/`src_h` son las dimensiones reales que entrega la captura; si no coinciden
/// con la resolución pedida, FFmpeg escala en GPU/CPU con swscale.
pub fn build_command(
    cfg: &Config,
    out: &Path,
    src_w: u32,
    src_h: u32,
    audio: &AudioSelection,
) -> (&'static Path, Vec<String>) {
    let mut a: Vec<String> = Vec::new();

    a.extend(["-hide_banner".into(), "-loglevel".into(), "warning".into()]);
    a.extend(["-nostats".into(), "-y".into()]);

    // Entrada de vídeo: frames BGRA crudos por stdin.
    //
    // El pipe no transporta timestamps, así que se pide a FFmpeg que selle cada frame
    // en el instante en que lo lee. Como el escritor entrega cada frame en cuanto se
    // captura, ese instante sigue al present real de DXGI y el muxer interpola con
    // tiempos reales. `-framerate` sigue fijando la base temporal de la entrada y el
    // hint de fps que NVENC usa para el rate control (subirlo degrada la calidad).
    a.extend(["-use_wallclock_as_timestamps".into(), "1".into()]);
    a.extend(["-f".into(), "rawvideo".into()]);
    a.extend(["-pix_fmt".into(), "bgra".into()]);
    a.extend(["-s".into(), format!("{src_w}x{src_h}")]);
    a.extend(["-framerate".into(), cfg.fps.to_string()]);
    a.extend(["-i".into(), "pipe:0".into()]);

    // Entradas de audio opcionales.
    let mut audio_inputs = 0u32;
    if let Some(dev) = &audio.desktop {
        a.extend(["-f".into(), "dshow".into()]);
        a.extend(["-i".into(), format!("audio={dev}")]);
        audio_inputs += 1;
    }
    if let Some(dev) = &audio.mic {
        a.extend(["-f".into(), "dshow".into()]);
        a.extend(["-i".into(), format!("audio={dev}")]);
        audio_inputs += 1;
    }

    // Mapeo explícito: si no, con audio el primer stream podría ser incorrecto.
    a.extend(["-map".into(), "0:v:0".into()]);
    for i in 0..audio_inputs {
        a.extend(["-map".into(), format!("{}:a:0", i + 1)]);
    }

    // VFR: se conservan los timestamps reales. Ni se duplican frames para rellenar una
    // rejilla fija ni se tiran los que llegan después de un hueco real.
    a.extend(["-fps_mode".into(), "passthrough".into()]);

    // Cadena de vídeo: convertir a NV12 (lo que come NVENC) y escalar si hace falta.
    let vf = if src_w != cfg.width || src_h != cfg.height {
        format!(
            "scale={w}:{h}:flags=bicubic:force_original_aspect_ratio=decrease,\
             pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black,format=nv12",
            w = cfg.width,
            h = cfg.height
        )
    } else {
        "format=nv12".to_string()
    };
    a.extend(["-vf".into(), vf]);
    a.extend(["-pix_fmt".into(), "nv12".into()]);

    // Codificador NVENC.
    a.extend(["-c:v".into(), cfg.codec.encoder().into()]);
    a.extend(["-preset".into(), cfg.preset.clone()]);
    a.extend(["-tune".into(), "hq".into()]);
    match cfg.rate_mode {
        RateMode::Bitrate => {
            let m = format!("{}M", cfg.bitrate_mbps);
            a.extend(["-rc".into(), "vbr".into()]);
            a.extend(["-b:v".into(), m.clone()]);
            a.extend(["-maxrate".into(), m]);
            a.extend(["-bufsize".into(), format!("{}M", cfg.bitrate_mbps * 2)]);
        }
        RateMode::Cq => {
            a.extend(["-rc".into(), "constqp".into()]);
            a.extend(["-qp".into(), cfg.cq.to_string()]);
        }
    }
    // GOP de 2 segundos: mejor calidad y búsqueda cómoda al acelerar en el editor.
    a.extend(["-g".into(), (cfg.fps * 2).to_string()]);
    a.extend(["-rc-lookahead".into(), "0".into()]);

    // Etiquetado de color estándar para escritorio SDR.
    a.extend([
        "-colorspace".into(),
        "bt709".into(),
        "-color_primaries".into(),
        "bt709".into(),
        "-color_trc".into(),
        "bt709".into(),
        "-color_range".into(),
        "tv".into(),
    ]);

    if audio_inputs > 0 {
        if cfg.container == Container::Webm {
            a.extend(["-c:a".into(), "libopus".into()]);
        } else {
            a.extend(["-c:a".into(), "aac".into()]);
        }
        a.extend(["-b:a".into(), "192k".into()]);
        a.extend(["-ac".into(), "2".into()]);
    }

    // Muxer + archivo.
    a.extend(["-f".into(), cfg.container.format_name().into()]);
    a.push(out.to_string_lossy().to_string());

    (ffmpeg::ffmpeg(), a)
}

/// Representación legible del comando (para logs y para `--print-cmd`).
pub fn command_line(program: &Path, args: &[String]) -> String {
    let mut s = program.display().to_string();
    for arg in args {
        s.push(' ');
        if arg.contains(' ') {
            s.push('"');
            s.push_str(arg);
            s.push('"');
        } else {
            s.push_str(arg);
        }
    }
    s
}

// ---------------------------------------------------------------------------
// Estado compartido con la UI
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct Shared {
    pub phase: AtomicU8,
    /// Frames que presentó el escritorio (entregados por DXGI, ya capturados).
    pub captured: AtomicU64,
    /// Frames que se enviaron a codificar.
    pub frames: AtomicU64,
    /// Descartados totales (obsoletos + late-drops).
    pub dropped: AtomicU64,
    /// Frames obsoletos: DXGI tenía uno más nuevo y se quedó solo ese.
    pub superseded: AtomicU64,
    /// Entregas sin imagen nueva (solo se movió el puntero).
    pub pointer: AtomicU64,
    /// Frames reales en los que se compuso el cursor del ratón.
    pub cursor: AtomicU64,
    /// Late-drops: frames repetidos/fuera de orden o descartados por backpressure.
    pub late: AtomicU64,
    pub elapsed_ms: AtomicU64,
    pub log: Mutex<Vec<String>>,
    pub error: Mutex<Option<String>>,
    /// Aviso no fatal para la UI (p. ej. "ventana minimizada: grabación en pausa").
    pub note: Mutex<Option<String>>,
    pub command: Mutex<Option<String>>,
}

impl Shared {
    fn set_error(&self, msg: String) {
        let mut e = self.error.lock().unwrap();
        if e.is_none() {
            *e = Some(msg);
        }
    }

    fn set_note(&self, msg: impl Into<String>) {
        let text = msg.into();
        let mut note = self.note.lock().unwrap();
        *note = if text.is_empty() { None } else { Some(text) };
    }

    fn push_log(&self, line: String) {
        let mut log = self.log.lock().unwrap();
        log.push(line);
        if log.len() > 60 {
            log.remove(0);
        }
    }
}

/// Instantánea de estado para pintar la UI.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub phase: u8,
    pub captured: u64,
    pub frames: u64,
    pub dropped: u64,
    pub cursor: u64,
    pub elapsed_ms: u64,
    pub size_bytes: u64,
    pub error: Option<String>,
    pub note: Option<String>,
}

// ---------------------------------------------------------------------------
// Recorder
// ---------------------------------------------------------------------------

pub struct Recorder {
    pub shared: Arc<Shared>,
    pub output: PathBuf,
    worker: Option<JoinHandle<()>>,
}

impl Recorder {
    /// Lanza el hilo de captura/encode. Vuelve de inmediato: la UI nunca se bloquea.
    pub fn start(cfg: &Config) -> Result<Recorder> {
        cfg.validate()?;
        let out = cfg.output_path()?;
        let shared = Arc::new(Shared::default());
        shared.phase.store(PHASE_RECORDING, Ordering::SeqCst);

        let worker_cfg = cfg.clone();
        let worker_out = out.clone();
        let worker_shared = shared.clone();
        let worker = thread::Builder::new()
            .name("neko-capture".into())
            .spawn(move || worker_main(worker_cfg, worker_out, worker_shared))
            .context("No se pudo crear el hilo de captura")?;

        Ok(Recorder {
            shared,
            output: out,
            worker: Some(worker),
        })
    }

    pub fn pause(&self) {
        let _ = self.shared.phase.compare_exchange(
            PHASE_RECORDING,
            PHASE_PAUSED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    pub fn resume(&self) {
        let _ = self.shared.phase.compare_exchange(
            PHASE_PAUSED,
            PHASE_RECORDING,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    /// Alterna pausa y devuelve `true` si quedó en pausa.
    pub fn toggle_pause(&self) -> bool {
        let phase = self.shared.phase.load(Ordering::SeqCst);
        if phase == PHASE_RECORDING {
            self.pause();
            true
        } else if phase == PHASE_PAUSED {
            self.resume();
            false
        } else {
            false
        }
    }

    /// Detiene la grabación y devuelve cuánto tardó el cierre (objetivo: < 2 s).
    pub fn stop(mut self) -> Duration {
        let t0 = Instant::now();
        self.shared.phase.store(PHASE_STOPPING, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        t0.elapsed()
    }

    pub fn snapshot(&self) -> Snapshot {
        let size_bytes = std::fs::metadata(&self.output).map(|m| m.len()).unwrap_or(0);
        Snapshot {
            phase: self.shared.phase.load(Ordering::SeqCst),
            captured: self.shared.captured.load(Ordering::SeqCst),
            frames: self.shared.frames.load(Ordering::SeqCst),
            dropped: self.shared.dropped.load(Ordering::SeqCst),
            cursor: self.shared.cursor.load(Ordering::SeqCst),
            elapsed_ms: self.shared.elapsed_ms.load(Ordering::SeqCst),
            size_bytes,
            error: self.shared.error.lock().unwrap().clone(),
            note: self.shared.note.lock().unwrap().clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Hilo de trabajo
// ---------------------------------------------------------------------------

fn worker_main(cfg: Config, out: PathBuf, shared: Arc<Shared>) {
    // 1) Captura primero: necesitamos el tamaño real antes de armar el comando FFmpeg.
    //
    // La fuente (pantalla, región o ventana) decide el recorte en la GPU. El tamaño de
    // salida es el del recorte: grabar una ventana de 800x600 no cuesta lo mismo que
    // grabar 4K, ni en copia ni en codificación.
    let target = match cfg.capture_source {
        CaptureSource::Full => Target::Full,
        CaptureSource::Region => match cfg.region {
            Some([x, y, w, h]) => Target::Region(Rect {
                left: x,
                top: y,
                width: w.max(2) as u32,
                height: h.max(2) as u32,
            }),
            None => {
                fail(&shared, &out, "No hay región elegida: definila en Ajustes".into());
                return;
            }
        },
        CaptureSource::Window => Target::Window(cfg.window_handle),
    };

    let mut capturer = match Capturer::new(cfg.monitor, cfg.record_cursor, target) {
        Ok(c) => c,
        Err(e) => {
            fail(&shared, &out, format!("Captura DXGI: {e:#}"));
            return;
        }
    };
    let (src_w, src_h) = capturer.size();
    shared.push_log(match cfg.capture_source {
        CaptureSource::Full => format!("Fuente: pantalla completa ({src_w}x{src_h})."),
        CaptureSource::Region => match cfg.region {
            Some([x, y, w, h]) => format!("Fuente: región {}x{} en ({x},{y}).", w, h),
            None => String::new(),
        },
        CaptureSource::Window => format!(
            "Fuente: ventana '{}' ({src_w}x{src_h} al empezar).",
            cfg.window_title
        ),
    });
    shared.push_log(if cfg.record_cursor {
        "Puntero: se compone el cursor del ratón en GPU.".to_string()
    } else {
        "Puntero: el cursor del ratón no se graba (ajuste desactivado).".to_string()
    });

    // 2) Audio opcional (nunca falla: si no hay dispositivos, se graba sin sonido).
    let audio = probe_audio(&cfg);
    for note in &audio.notes {
        shared.push_log(note.clone());
    }

    // 3) Spawn de FFmpeg.
    //
    // Con recorte se codifica al tamaño exacto de la región: ni escalado ni padding.
    let mut enc_cfg = cfg.clone();
    if cfg.capture_source != CaptureSource::Full {
        enc_cfg.width = src_w;
        enc_cfg.height = src_h;
    }
    let (program, args) = build_command(&enc_cfg, &out, src_w, src_h, &audio);
    let cmd_line = command_line(&program, &args);
    *shared.command.lock().unwrap() = Some(cmd_line.clone());
    shared.push_log(format!("Comando: {cmd_line}"));

    let mut child = match spawn_ffmpeg(&program, &args) {
        Ok(c) => c,
        Err(e) => {
            fail(&shared, &out, format!("FFmpeg no arrancó: {e:#}"));
            return;
        }
    };

    // 4) Drenar stderr en un hilo aparte (nunca llenar el pipe de FFmpeg).
    if let Some(stderr) = child.stderr.take() {
        let sh = shared.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if !line.trim().is_empty() {
                    sh.push_log(line);
                }
            }
        });
    }

    // 5) Detección temprana de fallo (encoder inválido, NVENC ocupado, etc.).
    thread::sleep(Duration::from_millis(150));
    if let Ok(Some(status)) = child.try_wait() {
        thread::sleep(Duration::from_millis(80));
        let log = shared.log.lock().unwrap().join(" | ");
        fail(
            &shared,
            &out,
            format!("FFmpeg terminó al iniciar ({status}). {log}"),
        );
        return;
    }

    // 6) Hilo escritor: único que toca stdin. Devuelve los buffers al pool.
    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            let _ = child.kill();
            fail(&shared, &out, "No se pudo abrir stdin de FFmpeg".into());
            return;
        }
    };
    let (tx_frames, rx_frames) = mpsc::sync_channel::<Vec<u8>>(2);
    let (tx_free, rx_free) = mpsc::sync_channel::<Vec<u8>>(4);
    let writer_done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer_done_flag = writer_done.clone();
    let writer_shared = shared.clone();
    let _writer = thread::spawn(move || {
        let mut stdin = stdin;
        for buf in rx_frames {
            if stdin.write_all(&buf).is_err() {
                writer_shared.push_log("El pipe hacia FFmpeg se cerró (encoder detenido)".into());
                let _ = stdin.flush();
                break;
            }
            let _ = tx_free.try_send(buf);
        }
        // Cerrar stdin = EOF; FFmpeg escribe el índice/cierre del MKV y termina.
        drop(stdin);
        writer_done_flag.store(true, Ordering::SeqCst);
    });

    // 7) Bucle de captura: se codifica SOLO cuando hay un frame nuevo real.
    //
    // El timer no fabrica frames: únicamente decide cuándo se puede emitir el
    // siguiente frame capturado. Esto elimina los frames viejos reenviados a ritmo
    // fijo, que era la causa de los parpadeos y de la mezcla de posiciones de ventana.
    let frame_size = (src_w as usize) * (src_h as usize) * 4;
    let interval = Duration::from_secs_f64(1.0 / cfg.fps as f64);
    // Ventana de bloqueo dentro de DXGI: ~un intervalo. Evita girar en vacío cuando
    // el escritorio está estático y evita acumular backlog cuando no lo está.
    let wait_ms = ((interval.as_secs_f64() * 1000.0).ceil() as u32).clamp(1, 20);
    let pacing = Pacing::new();
    let qpc_per_sec = capture::qpc_freq() as f64;
    let mut buf = vec![0u8; frame_size];
    let mut next_emit = Instant::now();
    let mut origin_qpc: Option<i64> = None;
    let mut last_present_qpc = i64::MIN;
    let mut paused_qpc: i64 = 0;
    let mut pause_mark: Option<i64> = None;
    // La ventana se minimizó: la pausa la provoca la app, no el usuario.
    let mut auto_paused = false;

    loop {
        // La ventana seguida puede minimizarse o cerrarse: ni un pánico ni un archivo
        // corrupto, solo pausa limpia o cierre ordenado con aviso.
        if let Some(state) = capturer.window_state() {
            match state {
                WindowState::Minimized if !auto_paused => {
                    auto_paused = true;
                    shared.phase.store(PHASE_PAUSED, Ordering::SeqCst);
                    shared.set_note("La ventana se minimizó: grabación en pausa");
                    shared.push_log("Ventana minimizada: pausa automática.".into());
                }
                WindowState::Alive if auto_paused => {
                    auto_paused = false;
                    shared.phase.store(PHASE_RECORDING, Ordering::SeqCst);
                    shared.set_note("");
                    shared.push_log("Ventana restaurada: se reanuda la grabación.".into());
                }
                WindowState::Gone => {
                    shared.set_note("La ventana se cerró: grabación detenida");
                    shared.push_log("La ventana seguida se cerró: se cierra el archivo.".into());
                    break;
                }
                _ => {}
            }
        }

        let phase = shared.phase.load(Ordering::SeqCst);
        if phase == PHASE_STOPPING {
            break;
        }
        if phase == PHASE_PAUSED {
            // En pausa no se captura ni se emite: el reloj de la grabación se detiene.
            if pause_mark.is_none() {
                pause_mark = Some(capture::qpc_now());
            }
            thread::sleep(Duration::from_millis(15));
            next_emit = Instant::now();
            continue;
        }
        if let Some(mark) = pause_mark.take() {
            paused_qpc += (capture::qpc_now() - mark).max(0);
            next_emit = Instant::now();
        }

        // Se captura sin esperar al timer: el primer `AcquireNextFrame` ya bloquea
        // hasta el siguiente present. Sumar aquí la espera del timer limitaba el
        // ritmo real a la mitad de los frames (timer + espera de DXGI).
        let drained = match capturer.drain(&mut buf, wait_ms) {
            Ok(d) => d,
            Err(e) => {
                shared.set_error(format!("Captura: {e:#}"));
                break;
            }
        };
        shared
            .captured
            .fetch_add(drained.delivered as u64, Ordering::Relaxed);
        if drained.pointer_only > 0 {
            shared
                .pointer
                .fetch_add(drained.pointer_only as u64, Ordering::Relaxed);
        }
        if drained.cursor > 0 {
            shared
                .cursor
                .fetch_add(drained.cursor as u64, Ordering::Relaxed);
        }
        if drained.superseded > 0 {
            shared
                .superseded
                .fetch_add(drained.superseded as u64, Ordering::Relaxed);
            shared
                .dropped
                .fetch_add(drained.superseded as u64, Ordering::Relaxed);
        }

        let Some(meta) = drained.meta else {
            // Nada nuevo en pantalla: no se envía ningún frame (ya no hay duplicados).
            next_emit = Instant::now();
            continue;
        };

        // Cap de fps: si el escritorio presenta más rápido que cfg.fps, el timer de
        // salida retrasa un poco este frame real. Nunca lo sustituye por otro ni lo
        // repite: el siguiente frame será el que capture DXGI en el turno siguiente.
        if Instant::now() < next_emit {
            pacing.wait_until(next_emit);
        }

        // La resolución cambió en caliente: se corta para no romper el archivo.
        if (src_w, src_h) != capturer.size() {
            shared.push_log("La pantalla cambió de resolución: se detiene la grabación".into());
            break;
        }

        // PTS real del frame: ticks de QPC desde el primer present, sin las pausas.
        let origin = *origin_qpc.get_or_insert(meta.present_qpc);
        if meta.present_qpc <= last_present_qpc {
            // Entrega repetida o fuera de orden: nunca se codifica hacia atrás.
            shared.late.fetch_add(1, Ordering::Relaxed);
            shared.dropped.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        last_present_qpc = meta.present_qpc;
        let pts_qpc = (meta.present_qpc - origin - paused_qpc).max(0);

        // El buffer lleno se manda; el siguiente se toma del pool.
        let mut spare = match rx_free.try_recv() {
            Ok(v) => v,
            Err(_) => vec![0u8; frame_size],
        };
        if spare.len() != frame_size {
            spare = vec![0u8; frame_size];
        }
        std::mem::swap(&mut spare, &mut buf);
        match tx_frames.try_send(spare) {
            Ok(()) => {
                shared.frames.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                // Backpressure: el encoder no da abasto; se descarta el frame capturado.
                shared.late.fetch_add(1, Ordering::Relaxed);
                shared.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }

        // Tiempo grabado real = PTS del último frame emitido.
        shared.elapsed_ms.store(
            (pts_qpc as f64 / qpc_per_sec * 1000.0) as u64,
            Ordering::Relaxed,
        );
        next_emit = Instant::now() + interval;
    }

    // 8) Cierre: soltar el canal -> escritor cierra stdin -> FFmpeg finaliza el MKV.
    drop(tx_frames);
    let deadline = Instant::now() + Duration::from_millis(1500);
    while !writer_done.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }

    let wait_deadline = Instant::now() + Duration::from_millis(2000);
    let mut exited = false;
    while Instant::now() < wait_deadline {
        match child.try_wait() {
            Ok(Some(_)) => {
                exited = true;
                break;
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => break,
        }
    }
    if !exited {
        shared.push_log("FFmpeg no cerró a tiempo: se fuerza la salida".into());
        let _ = child.kill();
        let _ = child.wait();
    }

    // Resumen verificable del fix: capturados / codificados / descartados.
    shared.push_log(format!(
        "Resumen: {} entregados por DXGI, {} codificados, {} descartados \
         ({} coalescidos, {} late-drops), {} entregas solo-puntero, {} frames con cursor.",
        shared.captured.load(Ordering::Relaxed),
        shared.frames.load(Ordering::Relaxed),
        shared.dropped.load(Ordering::Relaxed),
        shared.superseded.load(Ordering::Relaxed),
        shared.late.load(Ordering::Relaxed),
        shared.pointer.load(Ordering::Relaxed),
        shared.cursor.load(Ordering::Relaxed),
    ));

    shared.phase.store(PHASE_IDLE, Ordering::SeqCst);
}

fn spawn_ffmpeg(program: &Path, args: &[String]) -> Result<Child> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| {
            anyhow!(
                "{e}. No se pudo ejecutar '{}'; {}.",
                program.display(),
                ffmpeg::hint()
            )
        })
}

fn fail(shared: &Arc<Shared>, out: &Path, msg: String) {
    shared.set_error(msg);
    // Si FFmpeg dejó un archivo vacío/inutilizable, se elimina para no confundir.
    if let Ok(meta) = std::fs::metadata(out) {
        if meta.len() < 1024 {
            let _ = std::fs::remove_file(out);
        }
    }
    shared.phase.store(PHASE_IDLE, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// Validación rápida del entorno (para reportar al usuario)
// ---------------------------------------------------------------------------

/// Comprueba que el encoder NVENC elegido exista en el FFmpeg que se usa.
pub fn encoder_available(encoder: &str) -> Result<()> {
    let out = Command::new(ffmpeg::ffmpeg())
        .args(["-hide_banner", "-h", &format!("encoder={encoder}")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| anyhow!("No se pudo ejecutar ffmpeg ({}): {e}", ffmpeg::hint()))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string()
        + &String::from_utf8_lossy(&out.stderr);
    if text.contains("Unknown encoder") || text.contains("Codec not found") {
        bail!("El FFmpeg instalado no trae '{encoder}' (¿build sin NVENC?)");
    }
    Ok(())
}
