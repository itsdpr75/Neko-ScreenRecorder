// Traducciones de la interfaz.
//
// Los textos viven en `locales/<código>.txt` (una clave por línea, formato
// `clave=valor`) y se incrustan en el ejecutable con `include_str!`: la app sigue
// siendo un único .exe portable, sin archivos de idioma al lado.
//
// La lista canónica de claves está en `locales/keys.txt`; `build.rs` genera a partir
// de ella el global Slint `T` con un accesor por clave (`T.btn_record`, etc.).
// El idioma se elige en Ajustes o, si está en automático, con el de Windows.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{AppWindow, Tr};

/// Un idioma disponible en el selector.
pub struct Locale {
    pub code: &'static str,
    /// Nombre en el propio idioma.
    pub name: &'static str,
    data: &'static str,
}

macro_rules! locales {
    ($($code:literal => $name:literal : $path:literal),* $(,)?) => {
        pub const LOCALES: &[Locale] = &[
            $(Locale { code: $code, name: $name, data: include_str!($path) }),*
        ];
    };
}

locales! {
    "en" => "English" : "../locales/en.txt",
    "es" => "Español" : "../locales/es.txt",
    "pt" => "Português" : "../locales/pt.txt",
    "it" => "Italiano" : "../locales/it.txt",
    "ro" => "Română" : "../locales/ro.txt",
    "zh-hans" => "简体中文" : "../locales/zh-hans.txt",
    "zh-hk" => "繁體中文（粵語）" : "../locales/zh-hk.txt",
    "ko" => "한국어" : "../locales/ko.txt",
    "ja" => "日本語" : "../locales/ja.txt",
    "vi" => "Tiếng Việt" : "../locales/vi.txt",
    "ru" => "Русский" : "../locales/ru.txt",
    "uk" => "Українська" : "../locales/uk.txt",
    "hu" => "Magyar" : "../locales/hu.txt",
    "el" => "Ελληνικά" : "../locales/el.txt",
    "pl" => "Polski" : "../locales/pl.txt",
    "sr" => "Српски" : "../locales/sr.txt",
    "bg" => "Български" : "../locales/bg.txt",
    "de" => "Deutsch" : "../locales/de.txt",
    "nl" => "Nederlands" : "../locales/nl.txt",
    "sv" => "Svenska" : "../locales/sv.txt",
    "nb" => "Norsk bokmål" : "../locales/nb.txt",
    "da" => "Dansk" : "../locales/da.txt",
    "tr" => "Türkçe" : "../locales/tr.txt",
    "id" => "Bahasa Indonesia" : "../locales/id.txt",
    "ms" => "Bahasa Melayu" : "../locales/ms.txt",
    "hi" => "हिन्दी" : "../locales/hi.txt",
    "eu" => "Euskara" : "../locales/eu.txt",
    "ca" => "Català" : "../locales/ca.txt",
    "ca-val" => "Valencià" : "../locales/ca-val.txt",
    "cs" => "Čeština" : "../locales/cs.txt",
    "sk" => "Slovenčina" : "../locales/sk.txt",
    "hr" => "Hrvatski" : "../locales/hr.txt",
    "bs" => "Bosanski" : "../locales/bs.txt",
    "lt" => "Lietuvių" : "../locales/lt.txt",
    "lv" => "Latviešu" : "../locales/lv.txt",
    "et" => "Eesti" : "../locales/et.txt",
    "sl" => "Slovenščina" : "../locales/sl.txt",
    "sq" => "Shqip" : "../locales/sq.txt",
    "gl" => "Galego" : "../locales/gl.txt",
    "fi" => "Suomi" : "../locales/fi.txt",
    "th" => "ไทย" : "../locales/th.txt",
    "fil" => "Filipino" : "../locales/fil.txt",
    "zh-wu" => "吴语" : "../locales/zh-wu.txt",
    "zh-nan" => "閩南語" : "../locales/zh-nan.txt",
    "zh-hak" => "客家話" : "../locales/zh-hak.txt",
    "zh-hsn" => "湘語" : "../locales/zh-hsn.txt",
    "zh-pnh" => "平話" : "../locales/zh-pnh.txt",
    "zh-fzo" => "福州話" : "../locales/zh-fzo.txt",
}

const KEY_LIST: &str = include_str!("../locales/keys.txt");

/// Claves en el mismo orden que los índices del global Slint `T`.
pub fn keys() -> impl Iterator<Item = &'static str> {
    KEY_LIST
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
}

struct Tables {
    /// Un mapa por idioma, en el mismo orden que `LOCALES`.
    by_locale: Vec<HashMap<&'static str, &'static str>>,
    english: HashMap<&'static str, &'static str>,
    spanish: HashMap<&'static str, &'static str>,
}

fn parse(data: &'static str) -> HashMap<&'static str, &'static str> {
    let mut map = HashMap::new();
    for line in data.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            map.insert(key.trim(), value.trim());
        }
    }
    map
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| Tables {
        by_locale: LOCALES.iter().map(|l| parse(l.data)).collect(),
        english: parse(include_str!("../locales/en.txt")),
        spanish: parse(include_str!("../locales/es.txt")),
    })
}

/// Índice del idioma activo (`0` = English).
fn current() -> &'static RwLock<usize> {
    static CURRENT: OnceLock<RwLock<usize>> = OnceLock::new();
    CURRENT.get_or_init(|| RwLock::new(detect_system()))
}

fn index_of(code: &str) -> Option<usize> {
    LOCALES.iter().position(|l| l.code.eq_ignore_ascii_case(code))
}

/// Cambia el idioma por código. Devuelve `false` si no se conoce.
pub fn set_code(code: &str) -> bool {
    match index_of(code) {
        Some(i) => {
            *current().write().unwrap() = i;
            true
        }
        None => false,
    }
}

/// Posición de un código dentro de `LOCALES`.
pub fn position(code: &str) -> Option<usize> {
    index_of(code)
}

/// Vuelve a detectar el idioma de Windows (opción "Automático").
pub fn use_system() {
    *current().write().unwrap() = detect_system();
}

pub fn set_index(i: i32) {
    if i >= 0 && (i as usize) < LOCALES.len() {
        *current().write().unwrap() = i as usize;
    }
}

/// Idiomas conocidos para el desplegable (nombre nativo).
pub fn names() -> Vec<&'static str> {
    LOCALES.iter().map(|l| l.name).collect()
}

fn unescape(value: &str) -> String {
    value.replace("\\n", "\n")
}

/// Texto traducido de una clave, en el idioma activo.
pub fn t(key: &str) -> String {
    let tables = tables();
    let i = *current().read().unwrap();
    let map = &tables.by_locale[i];
    map.get(key)
        .or_else(|| tables.english.get(key))
        .or_else(|| tables.spanish.get(key))
        .map(|v| unescape(v))
        .unwrap_or_default()
}

/// Texto traducido con `{}` sustituidos en orden por los argumentos.
pub fn tf(key: &str, args: &[&str]) -> String {
    let mut text = t(key);
    for arg in args {
        text = text.replacen("{}", arg, 1);
    }
    text
}

/// Vuelca todas las traducciones al global `T` y actualiza el título de la ventana.
pub fn apply(ui: &AppWindow) {
    let values: Vec<SharedString> = keys().map(|k| SharedString::from(t(k))).collect();
    ui.global::<Tr>()
        .set_s(ModelRc::new(VecModel::from(values)));
}

/// Claves que faltan en algún idioma (para la comprobación `--i18n-check`).
pub fn missing_keys() -> Vec<(String, Vec<&'static str>)> {
    let tables = tables();
    let mut out = Vec::new();
    for (locale, map) in LOCALES.iter().zip(tables.by_locale.iter()) {
        let missing: Vec<&'static str> = keys().filter(|k| !map.contains_key(k)).collect();
        if !missing.is_empty() {
            out.push((locale.code.to_string(), missing));
        }
    }
    out
}

/// Código del idioma de la interfaz de Windows, si está entre los traducidos.
fn detect_system() -> usize {
    let langid = unsafe {
        windows::Win32::Globalization::GetUserDefaultUILanguage() as u32
    };

    // Sublenguajes que no se distinguen con los 10 bits bajos.
    let exact = match langid {
        0x0404 | 0x0c04 | 0x1404 => Some("zh-hk"),
        0x0804 | 0x1004 | 0x0004 => Some("zh-hans"),
        0x201a => Some("bs"),
        0x141a => Some("hr"),
        0x181a | 0x1c1a | 0x241a | 0x281a => Some("sr"),
        _ => None,
    };
    if let Some(code) = exact {
        if let Some(i) = index_of(code) {
            return i;
        }
    }

    let primary = match langid & 0x3ff {
        0x02 => "bg",
        0x03 => "ca",
        0x04 => "zh-hans",
        0x05 => "cs",
        0x06 => "da",
        0x07 => "de",
        0x08 => "el",
        0x09 => "en",
        0x0a => "es",
        0x0b => "fi",
        0x0e => "hu",
        0x10 => "it",
        0x11 => "ja",
        0x12 => "ko",
        0x13 => "nl",
        0x14 => "nb",
        0x15 => "pl",
        0x16 => "pt",
        0x18 => "ro",
        0x19 => "ru",
        0x1a => "hr",
        0x1b => "sk",
        0x1c => "sq",
        0x1d => "sv",
        0x1e => "th",
        0x1f => "tr",
        0x21 => "id",
        0x22 => "uk",
        0x24 => "sl",
        0x25 => "et",
        0x26 => "lv",
        0x27 => "lt",
        0x2a => "vi",
        0x2d => "eu",
        0x38 => "gl",
        0x39 => "hi",
        0x3e => "ms",
        0x64 => "fil",
        _ => "en",
    };
    index_of(primary).unwrap_or(0)
}
