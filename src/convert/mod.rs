// Conversión de una grabación a otro códec/contenedor, sin bloquear la interfaz y
// sin tocar la grabación en curso (es un proceso FFmpeg independiente).
//
// El progreso sale de `-progress pipe:1`: FFmpeg escupe `out_time_us=...` y
// `speed=1.23x` cada poco. El primero se compara con la duración real del vídeo
// (ffprobe) para el porcentaje; el segundo se enseña tal cual (velocidad de conversión).
// Cancelar mata el proceso y borra el archivo a medias, para no dejar un `_conv` roto.

use std::io::{BufRead, BufReader};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result};

use crate::encoder::hw::Family as HwFamily;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------------------
// Opciones
// ---------------------------------------------------------------------------

/// Códec de vídeo. El contenedor se elige aparte: la interfaz solo ofrece las
/// combinaciones que FFmpeg admite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    H265,
    Av1,
    Vp9,
}

impl Codec {
    pub fn from_index(i: i32) -> Codec {
        match i {
            1 => Codec::H265,
            2 => Codec::Av1,
            3 => Codec::Vp9,
            _ => Codec::H264,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::H265 => "H.265",
            Codec::Av1 => "AV1",
            Codec::Vp9 => "VP9",
        }
    }

    /// Contenedores que admiten este códec.
    pub fn containers(self) -> &'static [Container] {
        match self {
            Codec::H264 | Codec::H265 => &[Container::Mp4, Container::Mkv],
            Codec::Av1 => &[Container::Mp4, Container::Mkv, Container::Webm],
            Codec::Vp9 => &[Container::Webm, Container::Mkv],
        }
    }

    /// ¿Hay encoder en la GPU para este códec? VP9 en NVIDIA no existe.
    pub fn gpu_available(self) -> bool {
        self != Codec::Vp9
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mkv,
    Webm,
}

impl Container {
    pub fn from_index(i: i32) -> Container {
        match i {
            1 => Container::Mkv,
            2 => Container::Webm,
            _ => Container::Mp4,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Container::Mp4 => "MP4",
            Container::Mkv => "MKV",
            Container::Webm => "WebM",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mkv => "mkv",
            Container::Webm => "webm",
        }
    }

    pub fn format_name(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mkv => "matroska",
            Container::Webm => "webm",
        }
    }

    /// ¿El contenedor admite este códec de audio sin recodificar (stream copy)?
    pub fn accepts_audio(self, codec: &str) -> bool {
        match self {
            Container::Mkv => true,
            Container::Webm => matches!(codec, "opus" | "vorbis" | "flac"),
            Container::Mp4 => matches!(
                codec,
                "aac" | "mp3" | "alac" | "ac3" | "eac3" | "opus" | "flac"
            ),
        }
    }
}

/// Qué hacer con la pista de audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audio {
    Copy,
    Aac,
    Opus,
    Mp3,
    Mute,
}

impl Audio {
    pub fn from_index(i: i32) -> Audio {
        match i {
            1 => Audio::Aac,
            2 => Audio::Opus,
            3 => Audio::Mp3,
            4 => Audio::Mute,
            _ => Audio::Copy,
        }
    }

}

/// Todo lo que el usuario elige en el panel de conversión.
#[derive(Clone, Debug)]
pub struct Options {
    pub container: Container,
    pub codec: Codec,
    /// Preset lento (mejor compresión) o rápido.
    pub slow: bool,
    /// Usar el encoder de la GPU cuando el códec lo tenga (se ignora en VP9).
    pub use_gpu: bool,
    /// Altura de salida; `None` = tamaño original.
    pub height: Option<u32>,
    /// FPS de salida; `None` = los del original.
    pub fps: Option<u32>,
    pub video_kbps: u32,
    pub audio: Audio,
    pub audio_kbps: u32,
}

impl Options {
    pub fn extension(&self) -> &'static str {
        self.container.extension()
    }

    /// "MP4 · H.264" para los mensajes de estado.
    pub fn label(&self) -> String {
        // Solo se anuncia "(GPU)" si de verdad se va a usar la GPU: en un PC sin
        // encoder compatible la codificación cae a CPU.
        let gpu = if self.use_gpu
            && self.codec.gpu_available()
            && crate::encoder::hw::family(encoder_for(self)) != HwFamily::Cpu
        {
            crate::i18n::t("msg_gpu_suffix")
        } else {
            String::new()
        };
        format!(
            "{} · {}{}",
            self.container.label(),
            self.codec.label(),
            gpu
        )
    }
}

// ---------------------------------------------------------------------------
// Construcción de la línea de comandos
// ---------------------------------------------------------------------------

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// Bitrate + margen de pico (VBR razonable: no se pasa del 1,5x ni del 3x en búfer).
fn rate_args(kbps: u32) -> Vec<String> {
    let k = kbps.max(200);
    vec![
        "-b:v".into(),
        format!("{k}k"),
        "-maxrate".into(),
        format!("{}k", k * 3 / 2),
        "-bufsize".into(),
        format!("{}k", k * 3),
    ]
}

/// Encoder real que se usará: el mejor de la GPU si está activada, o el de CPU.
fn encoder_for(o: &Options) -> &'static str {
    let candidates = match o.codec {
        Codec::H264 => crate::encoder::hw::H264_CANDIDATES,
        Codec::H265 => crate::encoder::hw::HEVC_CANDIDATES,
        Codec::Av1 => crate::encoder::hw::AV1_CANDIDATES,
        Codec::Vp9 => crate::encoder::hw::VP9_CANDIDATES,
    };
    if o.use_gpu {
        crate::encoder::hw::best(candidates)
    } else {
        // Sin GPU se salta la detección: el último candidato es siempre el de CPU.
        candidates[candidates.len() - 1]
    }
}

fn video_args(o: &Options) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let enc = encoder_for(o);
    a.extend(strs(&["-c:v", enc]));

    match crate::encoder::hw::family(enc) {
        HwFamily::Nvenc => {
            a.extend(strs(&[
                "-preset",
                if o.slow { "p7" } else { "p5" },
                "-rc",
                "vbr",
            ]));
        }
        HwFamily::Amf => {
            a.extend(strs(&[
                "-quality",
                if o.slow { "quality" } else { "speed" },
                "-rc",
                "vbr_peak",
            ]));
        }
        HwFamily::Qsv => {
            a.extend(strs(&[
                "-preset",
                if o.slow { "slow" } else { "veryfast" },
            ]));
        }
        HwFamily::Cpu => match o.codec {
            Codec::H264 | Codec::H265 => {
                let preset = if o.slow { "slow" } else { "veryfast" };
                a.extend(strs(&["-preset", preset]));
            }
            Codec::Av1 => {
                // libsvtav1 es mucho más lento que el encoder de GPU, pero existe
                // en cualquier máquina (por si no hay GPU compatible).
                a.extend(strs(&["-preset", if o.slow { "4" } else { "8" }]));
            }
            Codec::Vp9 => {
                a.extend(strs(&[
                    "-row-mt",
                    "1",
                    "-deadline",
                    "good",
                    "-cpu-used",
                    if o.slow { "2" } else { "5" },
                ]));
            }
        },
    }
    if enc == "libsvtav1" {
        // SVT-AV1 rechaza maxrate/bufsize en VBR; con -b:v elige su propio VBR.
        a.extend(strs(&["-b:v", &format!("{}k", o.video_kbps.max(200))]));
    } else {
        a.extend(rate_args(o.video_kbps));
    }

    if o.codec == Codec::H265 && o.container == Container::Mp4 {
        a.extend(strs(&["-tag:v", "hvc1"]));
    }

    // Escalado y fps opcionales, en un solo filtro.
    let mut filters: Vec<String> = Vec::new();
    if let Some(h) = o.height {
        filters.push(format!("scale=-2:{h}"));
    }
    if let Some(fps) = o.fps {
        filters.push(format!("fps={fps}"));
    }
    if !filters.is_empty() {
        a.push("-vf".into());
        a.push(filters.join(","));
    }

    a.extend(strs(&["-pix_fmt", "yuv420p"]));
    if o.container == Container::Mp4 {
        a.extend(strs(&["-movflags", "+faststart"]));
    }
    a
}

fn audio_args(o: &Options, source_audio: Option<&str>) -> Vec<String> {
    match o.audio {
        Audio::Mute => strs(&["-an"]),
        Audio::Copy => {
            // Copiar solo si el contenedor admite el códec original; si no, se
            // recodifica al nativo del contenedor (nunca se deja un muxer inválido).
            let copy_ok = source_audio
                .map(|c| o.container.accepts_audio(c))
                .unwrap_or(false);
            if copy_ok {
                strs(&["-c:a", "copy"])
            } else {
                default_audio(o.container, o.audio_kbps)
            }
        }
        Audio::Aac if o.container == Container::Webm => default_audio(o.container, o.audio_kbps),
        Audio::Mp3 if o.container == Container::Webm => default_audio(o.container, o.audio_kbps),
        Audio::Aac => {
            let mut a = strs(&["-c:a", "aac"]);
            a.push("-b:a".into());
            a.push(format!("{}k", o.audio_kbps.max(32)));
            a
        }
        Audio::Opus => {
            let mut a = strs(&["-c:a", "libopus"]);
            a.push("-b:a".into());
            a.push(format!("{}k", o.audio_kbps.max(32)));
            a
        }
        Audio::Mp3 => {
            let mut a = strs(&["-c:a", "libmp3lame"]);
            a.push("-b:a".into());
            a.push(format!("{}k", o.audio_kbps.max(32)));
            a
        }
    }
}

/// Códec de audio nativo del contenedor cuando hay que recodificar.
fn default_audio(container: Container, kbps: u32) -> Vec<String> {
    let mut a = match container {
        Container::Webm => strs(&["-c:a", "libopus"]),
        _ => strs(&["-c:a", "aac"]),
    };
    a.push("-b:a".into());
    a.push(format!("{}k", kbps.max(32)));
    a
}

// ---------------------------------------------------------------------------
// Proceso
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Running,
    /// Terminó: (milisegundos que tardó, ruta del archivo).
    Done(u64, PathBuf),
    Failed(String),
    Cancelled,
}

/// Trabajo de conversión en curso o terminado.
pub struct Conversion {
    pub input: PathBuf,
    pub options: Options,
    /// Porcentaje 0-100.
    pub progress: Arc<AtomicU8>,
    /// Velocidad de conversión (1.0 = tiempo real), tal como la reporta FFmpeg.
    speed: Arc<Mutex<f32>>,
    pub state: Arc<Mutex<State>>,
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<std::process::Child>>>,
}

impl Conversion {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut slot) = self.child.lock() {
            if let Some(child) = slot.as_mut() {
                let _ = child.kill();
            }
        }
    }

    pub fn progress(&self) -> u8 {
        self.progress.load(Ordering::SeqCst)
    }

    pub fn speed(&self) -> f32 {
        *self.speed.lock().unwrap()
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

}

/// Lanza la conversión en un hilo propio y devuelve el control al instante.
pub fn start(
    input: &Path,
    options: Options,
    duration_ms: u64,
    source_audio: Option<&str>,
) -> Result<Conversion> {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "video".into());
    let output = input.with_file_name(format!("{stem}_conv.{}", options.extension()));

    let mut args: Vec<String> = vec!["-hide_banner".into(), "-loglevel".into(), "error".into()];
    args.extend(strs(&["-nostats", "-progress", "pipe:1", "-y"]));
    args.push("-i".into());
    args.push(input.to_string_lossy().to_string());
    args.push("-map".into());
    args.push("0:v:0".into());
    if options.audio != Audio::Mute {
        args.push("-map".into());
        args.push("0:a:0?".into());
    }
    args.extend(strs(&["-map_metadata", "0"]));
    args.extend(video_args(&options));
    args.extend(audio_args(&options, source_audio));
    args.extend(strs(&["-f", options.container.format_name()]));
    args.push(output.to_string_lossy().to_string());

    let child = Command::new(crate::ffmpeg::ffmpeg())
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .with_context(|| crate::i18n::t("err_ffmpeg_run"))?;

    let progress = Arc::new(AtomicU8::new(0));
    let speed = Arc::new(Mutex::new(0.0f32));
    let state = Arc::new(Mutex::new(State::Running));
    let cancel = Arc::new(AtomicBool::new(false));
    let slot = Arc::new(Mutex::new(Some(child)));

    {
        let slot = slot.clone();
        let progress = progress.clone();
        let speed = speed.clone();
        let state = state.clone();
        let cancel = cancel.clone();
        let output_clone = output.clone();
        thread::Builder::new()
            .name("neko-convert".into())
            .spawn(move || {
                let started = Instant::now();

                // stderr en otro hilo: si se llena el pipe, FFmpeg se bloquea.
                let stderr_text = Arc::new(Mutex::new(String::new()));
                if let Ok(mut guard) = slot.lock() {
                    if let Some(child) = guard.as_mut() {
                        if let Some(stderr) = child.stderr.take() {
                            let text = stderr_text.clone();
                            thread::spawn(move || {
                                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                                    let mut t = text.lock().unwrap();
                                    if t.len() < 4000 {
                                        t.push_str(&line);
                                        t.push('\n');
                                    }
                                }
                            });
                        }
                        if let Some(stdout) = child.stdout.take() {
                            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                                if cancel.load(Ordering::SeqCst) {
                                    break;
                                }
                                if let Some(value) = line.strip_prefix("out_time_us=") {
                                    if let Ok(us) = value.trim().parse::<u64>() {
                                        if duration_ms > 0 {
                                            let pct = (us / 1000 * 100 / duration_ms).min(99);
                                            progress.store(pct as u8, Ordering::SeqCst);
                                        }
                                    }
                                } else if let Some(value) = line.strip_prefix("speed=") {
                                    // "speed=1.85x" (o "speed=N/A"). FFmpeg manda 0 en la
                                    // última línea; se conserva la última velocidad real
                                    // para que el panel no acabe en "x0.00".
                                    let v = value.trim().trim_end_matches('x');
                                    if let Ok(s) = v.parse::<f32>() {
                                        if s > 0.0 {
                                            *speed.lock().unwrap() = s;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                let mut status = None;
                if let Ok(mut guard) = slot.lock() {
                    if let Some(mut child) = guard.take() {
                        status = child.wait().ok();
                    }
                }

                let mut st = state.lock().unwrap();
                if cancel.load(Ordering::SeqCst) {
                    let _ = std::fs::remove_file(&output_clone);
                    *st = State::Cancelled;
                    return;
                }
                match status {
                    Some(s) if s.success() => {
                        progress.store(100, Ordering::SeqCst);
                        let elapsed = started.elapsed().as_millis() as u64;
                        *st = State::Done(elapsed, output_clone);
                    }
                    Some(s) => {
                        let err = stderr_text.lock().unwrap().trim().to_string();
                        let _ = std::fs::remove_file(&output_clone);
                        *st = State::Failed(if err.is_empty() {
                            crate::i18n::tf("err_ffmpeg_exit", &[&s.to_string()])
                        } else {
                            err.lines().last().unwrap_or(&err).to_string()
                        });
                    }
                    None => *st = State::Failed(crate::i18n::t("err_ffmpeg_wait")),
                }
            })?;
    }

    Ok(Conversion {
        input: input.to_path_buf(),
        options,
        progress,
        speed,
        state,
        cancel,
        child: slot,
    })
}
