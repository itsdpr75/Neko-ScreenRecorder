// Qué codificador de vídeo usar: NVIDIA (NVENC), AMD (AMF), Intel (QSV) o CPU.
//
// No basta con mirar si FFmpeg trae el encoder compilado: `h264_nvenc` aparece en
// cualquier build, aunque la máquina no tenga una GPU NVIDIA o el driver sea antiguo.
// Por eso, la primera vez que se pide un códec se hace una codificación de prueba de
// 3 frames a 256x144 contra cada candidato (unos 0,1-0,4 s por prueba); el primero
// que funciona se usa y el resultado se guarda en memoria: una sola prueba por
// encoder y proceso. Los candidatos van de GPU a CPU, así que en un PC antiguo
// (o sin GPU compatible) se acaba grabando con libx264/libx265/libsvtav1.
//
// Cada familia tiene sus propios flags de preset y control de tasa: los de NVENC
// (`-preset p7`, `-rc constqp`) NO existen en AMF ni en QSV, y al revés.

use crate::config::{Codec, Config, RateMode};
use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Familia del encoder según su nombre de FFmpeg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Nvenc,
    Amf,
    Qsv,
    Cpu,
}

/// Candidatos por códec, de GPU preferente a CPU.
pub const H264_CANDIDATES: &[&str] = &["h264_nvenc", "h264_amf", "h264_qsv", "libx264"];
pub const HEVC_CANDIDATES: &[&str] = &["hevc_nvenc", "hevc_amf", "hevc_qsv", "libx265"];
pub const AV1_CANDIDATES: &[&str] = &["av1_nvenc", "av1_amf", "av1_qsv", "libsvtav1"];
pub const VP9_CANDIDATES: &[&str] = &["libvpx-vp9"];

pub fn family(encoder: &str) -> Family {
    if encoder.ends_with("_nvenc") {
        Family::Nvenc
    } else if encoder.ends_with("_amf") {
        Family::Amf
    } else if encoder.ends_with("_qsv") {
        Family::Qsv
    } else {
        Family::Cpu
    }
}

/// Candidatos para grabar con este códec.
pub fn candidates(codec: Codec) -> &'static [&'static str] {
    match codec {
        Codec::H264 => H264_CANDIDATES,
        Codec::Hevc => HEVC_CANDIDATES,
        Codec::Av1 => AV1_CANDIDATES,
    }
}

/// Primer candidato que de verdad funcione en esta máquina (el último es CPU).
pub fn best(candidates: &'static [&'static str]) -> &'static str {
    for name in candidates {
        if works(name) {
            return name;
        }
    }
    candidates[candidates.len() - 1]
}

/// Etiquetas del selector de códec: "AV1 (av1_amf)", etc.
pub fn codec_labels() -> Vec<String> {
    [Codec::Av1, Codec::H264, Codec::Hevc]
        .iter()
        .map(|c| c.label())
        .collect()
}

fn cache() -> &'static Mutex<HashMap<&'static str, bool>> {
    static CACHE: OnceLock<Mutex<HashMap<&'static str, bool>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// ¿Este encoder codifica de verdad aquí? (resultado memorizado)
fn works(name: &'static str) -> bool {
    let mut cache = cache().lock().unwrap();
    if let Some(ok) = cache.get(name) {
        return *ok;
    }
    let ok = test_encode(name);
    cache.insert(name, ok);
    ok
}

/// Codifica 3 frames de color con el encoder pedido; éxito = arranca y termina bien.
fn test_encode(name: &str) -> bool {
    Command::new(crate::ffmpeg::ffmpeg())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=black:s=256x144:r=30:d=0.2",
            "-frames:v",
            "3",
            "-c:v",
            name,
            "-f",
            "null",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Flags del codificador elegido para la grabación (preset, rate control, GOP).
///
/// `cfg.preset` es "p6" (rápido) o "p7" (calidad) desde la interfaz; se traduce al
/// preset equivalente de cada familia.
pub fn video_args(encoder: &str, cfg: &Config) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let quality = cfg.preset != "p6";
    let gop = (cfg.fps * 2).to_string();
    let mbps = cfg.bitrate_mbps.max(1);
    let m = format!("{mbps}M");
    let bitrate = || {
        vec![
            "-b:v".to_string(),
            m.clone(),
            "-maxrate".to_string(),
            m.clone(),
            "-bufsize".to_string(),
            format!("{}M", mbps * 2),
        ]
    };

    match family(encoder) {
        Family::Nvenc => {
            a.extend(strs(&[
                "-preset",
                if quality { "p7" } else { "p6" },
                "-tune",
                "hq",
            ]));
            match cfg.rate_mode {
                RateMode::Bitrate => {
                    a.extend(strs(&["-rc", "vbr"]));
                    a.extend(bitrate());
                }
                RateMode::Cq => {
                    a.extend(strs(&["-rc", "constqp", "-qp", &cfg.cq.to_string()]));
                }
            }
            a.extend(strs(&["-g", &gop]));
            // Lookahead desactivado: solo suma latencia en grabación en vivo.
            a.extend(strs(&["-rc-lookahead", "0"]));
        }
        Family::Amf => {
            a.extend(strs(&[
                "-quality",
                if quality { "quality" } else { "speed" },
                "-usage",
                "transcoding",
            ]));
            match cfg.rate_mode {
                RateMode::Bitrate => {
                    a.extend(strs(&["-rc", "vbr_peak"]));
                    a.extend(bitrate());
                }
                RateMode::Cq => {
                    let qp = cfg.cq.to_string();
                    a.extend(["-rc".into(), "cqp".into()]);
                    for key in ["-qp_i", "-qp_p", "-qp_b"] {
                        a.push(key.into());
                        a.push(qp.clone());
                    }
                }
            }
            a.extend(strs(&["-g", &gop]));
        }
        Family::Qsv => {
            a.extend(strs(&[
                "-preset",
                if quality { "slow" } else { "veryfast" },
            ]));
            match cfg.rate_mode {
                RateMode::Bitrate => a.extend(bitrate()),
                RateMode::Cq => {
                    a.extend(strs(&["-global_quality", &cfg.cq.to_string()]));
                }
            }
            a.extend(strs(&["-g", &gop]));
        }
        Family::Cpu => {
            match encoder {
                "libx265" => {
                    a.extend(strs(&[
                        "-preset",
                        if quality { "veryfast" } else { "ultrafast" },
                    ]));
                    // Sin esto, x265 llena el log con sus estadísticas.
                    a.extend(strs(&["-x265-params", "log-level=error"]));
                }
                "libsvtav1" => {
                    a.extend(strs(&["-preset", if quality { "9" } else { "12" }]));
                }
                _ => {
                    a.extend(strs(&[
                        "-preset",
                        if quality { "veryfast" } else { "ultrafast" },
                    ]));
                }
            }
            match cfg.rate_mode {
                // SVT-AV1 rechaza maxrate/bufsize en modo VBR ("Max Bitrate only
                // supported with CRF mode"): con -b:v ya elige su propio VBR.
                RateMode::Bitrate if encoder == "libsvtav1" => {
                    a.extend(strs(&["-b:v", &m]));
                }
                RateMode::Bitrate => a.extend(bitrate()),
                RateMode::Cq => a.extend(strs(&["-crf", &cfg.cq.to_string()])),
            }
            a.extend(strs(&["-g", &gop]));
        }
    }
    a
}

/// Nombre legible de la familia, para el log de la grabación.
pub fn family_label(encoder: &str) -> &'static str {
    match family(encoder) {
        Family::Nvenc => "NVIDIA NVENC",
        Family::Amf => "AMD AMF",
        Family::Qsv => "Intel Quick Sync",
        Family::Cpu => "CPU",
    }
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}
