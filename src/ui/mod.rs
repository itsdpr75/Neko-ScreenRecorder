// Puente entre la interfaz Slint y el motor de grabación.
// Todo lo que toca la UI ocurre en el hilo de la interfaz; el trabajo pesado vive
// en sus propios hilos ("neko-capture", "neko-scan", "neko-convert"), por lo que la
// ventana nunca se congela mientras se graba, se escanea la carpeta o se convierte.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};

use crate::capture::{Capturer, Target};
use crate::config::{
    CaptureSource, Codec, Config, Container, RateMode, BITRATE_PRESETS, FPS_PRESETS, RES_PRESETS,
};
use crate::convert::{self, Audio, Container as ConvContainer, Conversion, Options};
use crate::encoder::{self, Recorder};
use crate::hotkeys::{self, Action, KeyCodes};
use crate::i18n;
use crate::library;
use crate::window::{self, WindowInfo};
use crate::{AppWindow, RecordingEntry, RegionOverlay};

/// Una tarjeta de la biblioteca, con su estado de interfaz (preset elegido).
struct RecUi {
    path: PathBuf,
    name: String,
    summary: String,
    detail: String,
    /// Formato de imagen ya cargado (se cachea para no recargar el PNG cada tick).
    image: Option<slint::Image>,
    /// Metadatos completos (duración, audio, bitrate) para el conversor.
    meta: library::Meta,
}

/// Vídeo cargado en el panel de conversión.
#[derive(Clone)]
struct ConvTarget {
    path: PathBuf,
    duration_ms: u64,
    audio: Option<String>,
}

struct AppState {
    cfg: RefCell<Config>,
    rec: RefCell<Option<Recorder>>,
    /// Resultado del cierre que corre en segundo plano: (ruta, duración del cierre).
    stop_rx: RefCell<Option<mpsc::Receiver<(String, Duration)>>>,
    keys: KeyCodes,
    hot_rx: RefCell<Option<mpsc::Receiver<Action>>>,

    /// Ventanas enumeradas para el selector de fuente.
    windows: RefCell<Vec<WindowInfo>>,
    /// Overlay de selección de región abierto.
    overlay: RefCell<Option<RegionOverlay>>,
    /// Al aceptar la región, ¿hay que empezar a grabar?
    overlay_then_record: Cell<bool>,

    /// Grabaciones escaneadas.
    library: RefCell<Vec<RecUi>>,
    scan_rx: RefCell<Option<mpsc::Receiver<Vec<library::Entry>>>>,
    scanning: Cell<bool>,
    /// Conversiones en curso.
    conversions: RefCell<Vec<Conversion>>,
    /// Mensajes de conversiones ya terminadas, por ruta.
    conv_msgs: RefCell<HashMap<String, String>>,
    /// ¿La última conversión de esa ruta terminó bien? (para el 100 % del panel).
    conv_ok: RefCell<HashMap<String, bool>>,
    /// Vídeo cargado en el panel de conversión (None = panel cerrado).
    conv_target: RefCell<Option<ConvTarget>>,
    /// Reloj de la interfaz (200 ms). Con el overlay de región abierto se detiene:
    /// cualquier callback en ese momento cortaba la captura del ratón al arrastrar.
    timer: Rc<Timer>,
    ui_weak: slint::Weak<AppWindow>,
    /// Firma del último modelo publicado (para no reconstruirlo en cada tick).
    model_sig: RefCell<String>,
}

impl AppState {
    fn set_status(&self, ui: &AppWindow, msg: impl Into<String>) {
        ui.set_status(msg.into().into());
    }
}

/// Texto traducido (atajo local para no repetir `i18n::`).
fn t(key: &str) -> String {
    i18n::t(key)
}

/// Texto traducido con argumentos posicionales.
fn tf(key: &str, args: &[&str]) -> String {
    i18n::tf(key, args)
}

/// "Error: ..." en el idioma activo.
fn err_status(msg: impl std::fmt::Display) -> String {
    format!("{}: {msg}", t("err_prefix"))
}

/// Rellena el desplegable de idiomas: "Automático" + nombres nativos.
fn refresh_language_list(ui: &AppWindow) {
    let mut names: Vec<SharedString> = vec![t("lang_auto").into()];
    names.extend(i18n::names().iter().map(|n| SharedString::from(*n)));
    ui.set_language_list(ModelRc::new(VecModel::from(names)));
}

/// Lanza la aplicación con interfaz.
pub fn run(cfg: Config) -> Result<()> {
    let ui = AppWindow::new()?;

    // Idioma: el guardado en la configuración o, si está vacío, el de Windows.
    if !cfg.language.is_empty() {
        i18n::set_code(&cfg.language);
    }
    i18n::apply(&ui);
    refresh_language_list(&ui);
    let lang_index = if cfg.language.is_empty() {
        0
    } else {
        i18n::position(&cfg.language).map(|i| i as i32 + 1).unwrap_or(0)
    };
    ui.set_s_language_index(lang_index);

    let (record_vk, pause_vk) = (
        hotkeys::vk_from_name(&cfg.hotkey_record).unwrap_or(0x78),
        hotkeys::vk_from_name(&cfg.hotkey_pause).unwrap_or(0x79),
    );

    let app = Rc::new(AppState {
        cfg: RefCell::new(cfg),
        rec: RefCell::new(None),
        stop_rx: RefCell::new(None),
        keys: Arc::new(Mutex::new((record_vk, pause_vk))),
        hot_rx: RefCell::new(None),
        windows: RefCell::new(Vec::new()),
        overlay: RefCell::new(None),
        overlay_then_record: Cell::new(false),
        library: RefCell::new(Vec::new()),
        scan_rx: RefCell::new(None),
        scanning: Cell::new(false),
        conversions: RefCell::new(Vec::new()),
        conv_msgs: RefCell::new(HashMap::new()),
        conv_ok: RefCell::new(HashMap::new()),
        conv_target: RefCell::new(None),
        timer: Rc::new(Timer::default()),
        ui_weak: ui.as_weak(),
        model_sig: RefCell::new(String::new()),
    });

    // Hilo de atajos globales.
    let (hk_tx, hk_rx) = mpsc::channel();
    hotkeys::spawn(app.keys.clone(), hk_tx);
    *app.hot_rx.borrow_mut() = Some(hk_rx);

    // Estado inicial de la interfaz.
    apply_config(&ui, &app.cfg.borrow());
    ui.set_state("idle".into());
    ui.set_status(t("status_ready").into());

    // Detección del encoder en segundo plano: probar NVENC/AMF/QSV tarda unas
    // décimas por candidato, así que no se bloquea el arranque. Al terminar, el
    // selector de códec muestra el encoder real de esta máquina; si FFmpeg no
    // arranca o no trae ningún encoder utilizable, se avisa en la barra de estado.
    {
        let weak = ui.as_weak();
        let codec = app.cfg.borrow().codec;
        thread::spawn(move || {
            let labels: Vec<SharedString> = encoder::hw::codec_labels()
                .into_iter()
                .map(SharedString::from)
                .collect();
            let probe = encoder::encoder_available(codec.encoder());
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_s_codec_labels(ModelRc::new(VecModel::from(labels)));
                    if let Err(e) = probe {
                        ui.set_status(err_status(e).into());
                    }
                }
            });
        });
    }

    // --- Callbacks --------------------------------------------------------
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_toggle_record(move || {
            if let Some(ui) = weak.upgrade() {
                toggle_record(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_toggle_pause(move || {
            if let Some(ui) = weak.upgrade() {
                toggle_pause(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_open_settings(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_library_open(false);
                close_convert(&app, &ui);
                ui.set_settings_open(true);
                reload_windows(&app, &ui);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_close_settings(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_settings_open(false);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_open_library(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_settings_open(false);
                ui.set_library_open(true);
                start_scan(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_close_recordings(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_library_open(false);
                close_convert(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_recordings_refresh(move || {
            if let Some(ui) = weak.upgrade() {
                start_scan(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_reload_windows(move || {
            if let Some(ui) = weak.upgrade() {
                reload_windows(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_pick_region(move || {
            if let Some(ui) = weak.upgrade() {
                open_region_overlay(&app, &ui, false);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_save_settings(move || {
            if let Some(ui) = weak.upgrade() {
                save_settings(&app, &ui);
            }
        });
    }
    ui.on_rec_play(move |path| {
        let _ = library::play(std::path::Path::new(path.as_str()));
    });
    ui.on_rec_reveal(move |path| {
        let _ = library::reveal(std::path::Path::new(path.as_str()));
    });
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_rec_convert(move |path| {
            if let Some(ui) = weak.upgrade() {
                open_convert(&app, &ui, path.as_str());
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_rec_cancel(move |path| {
            if let Some(ui) = weak.upgrade() {
                cancel_conversion(&app, &ui, path.as_str());
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_conv_start(move || {
            if let Some(ui) = weak.upgrade() {
                start_convert(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        // Cancelar = cancelar la conversión si está en marcha; si no, cerrar el panel.
        ui.on_conv_cancel(move || {
            if let Some(ui) = weak.upgrade() {
                if ui.get_conv_running() {
                    let path = app
                        .conv_target
                        .borrow()
                        .as_ref()
                        .map(|t| t.path.to_string_lossy().to_string())
                        .unwrap_or_default();
                    cancel_conversion(&app, &ui, &path);
                    ui.set_conv_status(t("msg_conv_cancelling").into());
                } else {
                    close_convert(&app, &ui);
                }
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_conv_close(move || {
            if let Some(ui) = weak.upgrade() {
                // Cerrar el panel no cancela: la tarjeta sigue mostrando el progreso.
                close_convert(&app, &ui);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_conv_codec_changed(move |idx| {
            if let Some(ui) = weak.upgrade() {
                sync_containers(&app, &ui, idx);
            }
        });
    }
    {
        let app = app.clone();
        let weak = ui.as_weak();
        ui.on_language_changed(move |idx| {
            if let Some(ui) = weak.upgrade() {
                if idx <= 0 {
                    i18n::use_system();
                } else {
                    i18n::set_index(idx - 1);
                }
                i18n::apply(&ui);
                refresh_language_list(&ui);
                apply_config(&ui, &app.cfg.borrow());
                ui.set_status(t("status_ready").into());
                // Las tarjetas y el panel de conversión se regeneran con el nuevo idioma.
                publish_library(&app, &ui, true);
            }
        });
    }

    // --- Refresco periódico ------------------------------------------------
    arm_timer(&app);

    // Aviso inicial del espacio de vídeos de la carpeta configurada.
    ui.set_rec_folder(app.cfg.borrow().resolved_output_dir().display().to_string().into());

    ui.run()?;

    // Al cerrar la ventana nunca se deja un archivo abierto.
    if let Some(rec) = app.rec.borrow_mut().take() {
        let _ = rec.stop();
    }
    for conv in app.conversions.borrow().iter() {
        conv.cancel();
    }
    app.timer.stop();
    Ok(())
}

/// Arranca (o rearma) el reloj de 200 ms de la interfaz.
///
/// El cierre captura referencias débiles: el reloj no mantiene viva la aplicación.
fn arm_timer(app: &Rc<AppState>) {
    let weak_app = Rc::downgrade(app);
    let weak_ui = app.ui_weak.clone();
    app.timer.start(
        TimerMode::Repeated,
        Duration::from_millis(200),
        move || {
            let (Some(app), Some(ui)) = (weak_app.upgrade(), weak_ui.upgrade()) else {
                return;
            };
            refresh(&app, &ui);
        },
    );
}

/// Se ejecuta cada 200 ms: atajos pendientes, overlay, fin de grabación en segundo
/// plano, estadísticas en vivo, resultados del escaneo y progreso de conversiones.
fn refresh(app: &Rc<AppState>, ui: &AppWindow) {
    // 0) Con el overlay de región abierto no se toca NADA de la ventana principal.
    if app.overlay.borrow().is_some() {
        return;
    }

    // 1) Atajos globales.
    let mut actions: Vec<Action> = Vec::new();
    if let Some(rx) = app.hot_rx.borrow().as_ref() {
        while let Ok(action) = rx.try_recv() {
            actions.push(action);
        }
    }
    for action in actions {
        match action {
            Action::ToggleRecord => toggle_record(app, ui),
            Action::TogglePause => toggle_pause(app, ui),
        }
    }

    // 2) Resultado del cierre lanzado en segundo plano.
    let stop_result = app
        .stop_rx
        .borrow()
        .as_ref()
        .and_then(|rx| rx.try_recv().ok());
    if let Some((path, elapsed)) = stop_result {
        *app.stop_rx.borrow_mut() = None;
        ui.set_state("idle".into());
        ui.set_status(tf("msg_saved", &[&path, &format!("{:.2}", elapsed.as_secs_f64())]).into());
        // La grabación nueva aparece en la biblioteca sin pulsar nada.
        if ui.get_library_open() {
            start_scan(app, ui);
        }
    }

    // 3) Estadísticas de la grabación activa.
    let snapshot = app.rec.borrow().as_ref().map(|r| r.snapshot());
    if let Some(s) = snapshot {
        if let Some(err) = s.error {
            if let Some(rec) = app.rec.borrow_mut().take() {
                let _ = rec.stop();
            }
            ui.set_state("idle".into());
            ui.set_status(err_status(err).into());
            return;
        }
        ui.set_elapsed(format_hms(s.elapsed_ms).into());
        let secs = (s.elapsed_ms as f64 / 1000.0).max(0.001);
        ui.set_fps_live(format!("{:.1} fps", s.frames as f64 / secs).into());
        ui.set_size_live(format!("{:.1} MB", s.size_bytes as f64 / 1_000_000.0).into());
        ui.set_stats(
            tf(
                "stats_dxgi",
                &[
                    &s.captured.to_string(),
                    &s.frames.to_string(),
                    &s.dropped.to_string(),
                    &s.cursor.to_string(),
                ],
            )
            .into(),
        );
        if let Some(note) = s.note {
            ui.set_status(note.into());
        }
        if s.phase == encoder::PHASE_PAUSED && ui.get_state().as_str() != "paused" {
            ui.set_state("paused".into());
        } else if s.phase == encoder::PHASE_RECORDING && ui.get_state().as_str() == "paused" {
            // La ventana seguida se restauró sola.
            ui.set_state("recording".into());
        }
    } else if app.stop_rx.borrow().is_none() {
        ui.set_elapsed("00:00:00".into());
        ui.set_fps_live("0.0 fps".into());
        ui.set_size_live("0.0 MB".into());
    }

    // 4) Resultado del escaneo de la biblioteca.
    let scanned = app.scan_rx.borrow().as_ref().and_then(|rx| rx.try_recv().ok());
    if let Some(entries) = scanned {
        *app.scan_rx.borrow_mut() = None;
        app.scanning.set(false);
        // Se conserva el preset elegido por el usuario para cada archivo.
        let list: Vec<RecUi> = entries
            .into_iter()
            .map(|e| {
                let summary = e.summary();
                let detail = e.detail();
                let image = e.thumb.as_deref().and_then(load_image);
                RecUi {
                    image,
                    meta: e.meta,
                    path: e.path,
                    name: e.name,
                    summary,
                    detail,
                }
            })
            .collect();
        let count = list.len();
        *app.library.borrow_mut() = list;
        let count_text = count.to_string();
        ui.set_rec_count(tf("recordings_count", &[&count_text]).into());
        ui.set_rec_status(tf("msg_library_count", &[&count_text]).into());
        publish_library(app, ui, true);
    }

    // 5) Conversiones en curso.
    poll_conversions(app, ui);
}

/// Ventana en primer plano enumerada: rellena el desplegable de Ajustes.
fn reload_windows(app: &Rc<AppState>, ui: &AppWindow) {
    let pid = std::process::id();
    let list = window::list(pid);
    let labels: Vec<slint::SharedString> = list
        .iter()
        .map(|w| {
            // Título recortado: el desplegable no necesita 120 caracteres.
            let title = if w.title.len() > 60 {
                format!("{}…", &w.title[..59])
            } else {
                w.title.clone()
            };
            title.into()
        })
        .collect();

    // Se intenta mantener seleccionada la ventana ya configurada.
    let cfg = app.cfg.borrow();
    let selected = list
        .iter()
        .position(|w| w.handle as i64 == cfg.window_handle)
        .map(|i| i as i32)
        .unwrap_or(-1);
    drop(cfg);

    ui.set_window_list(ModelRc::new(VecModel::from(labels)));
    ui.set_s_window_index(selected);
    *app.windows.borrow_mut() = list;
}

fn open_region_overlay(app: &Rc<AppState>, ui: &AppWindow, then_record: bool) {
    if app.overlay.borrow().is_some() {
        return;
    }
    // Foto congelada del escritorio: sin ella el overlay sería una cortina negra.
    let (shot, has_shot, phys_w, phys_h) = match grab_desktop(&app.cfg.borrow()) {
        Ok((image, w, h)) => (image, true, w, h),
        Err(_) => (
            slint::Image::default(),
            false,
            app.cfg.borrow().width,
            app.cfg.borrow().height,
        ),
    };
    let scale = dpi_scale();
    // Tamaño LÓGICO del overlay = píxeles físicos / escala. La ventana nace ya con este
    // tamaño y sin marco, en (0,0): así el contenido mide exactamente lo mismo que la
    // pantalla y la selección cae donde se arrastra. (Antes se entraba en fullscreen
    // después de mostrar; la ventana crecía por fuera de Slint y el contenido se
    // quedaba en 1280x720, dejando franjas negras abajo y a la derecha.)
    let (vw, vh) = (phys_w as f32 / scale, phys_h as f32 / scale);

    let Ok(overlay) = RegionOverlay::new() else {
        app.set_status(ui, err_status(t("err_region_overlay")));
        return;
    };

    overlay.set_vw(vw);
    overlay.set_vh(vh);
    overlay.set_shot(shot);
    overlay.set_has_shot(has_shot);
    overlay.set_scale_factor(scale);

    // Aceptar: se calculan los píxeles físicos a partir de la selección lógica.
    {
        let app = app.clone();
        let weak_main = ui.as_weak();
        let weak_overlay = overlay.as_weak();
        overlay.on_accepted(move || {
            let Some(overlay) = weak_overlay.upgrade() else { return };
            let Some(ui) = weak_main.upgrade() else { return };
            let scale = overlay.get_scale_factor();
            let x1 = overlay.get_start_x().min(overlay.get_cur_x()) * scale;
            let y1 = overlay.get_start_y().min(overlay.get_cur_y()) * scale;
            let x2 = overlay.get_start_x().max(overlay.get_cur_x()) * scale;
            let y2 = overlay.get_start_y().max(overlay.get_cur_y()) * scale;
            overlay.hide().ok();

            let width = (x2 - x1).round() as i32 & !1;
            let height = (y2 - y1).round() as i32 & !1;
            if width < 16 || height < 16 {
                app.set_status(&ui, tf("msg_region_small", &[]));
                *app.overlay.borrow_mut() = None;
                arm_timer(&app);
                return;
            }
            {
                let mut cfg = app.cfg.borrow_mut();
                cfg.region = Some([x1.round() as i32, y1.round() as i32, width, height]);
                cfg.capture_source = CaptureSource::Region;
                let _ = cfg.save();
            }
            *app.overlay.borrow_mut() = None;
            arm_timer(&app);
            apply_config(&ui, &app.cfg.borrow());
            app.set_status(
                &ui,
                tf(
                    "msg_region_set",
                    &[
                        &width.to_string(),
                        &height.to_string(),
                        &x1.round().to_string(),
                        &y1.round().to_string(),
                    ],
                ),
            );
            let then_record = app.overlay_then_record.get();
            if then_record {
                toggle_record(&app, &ui);
            }
        });
    }
    {
        let weak_overlay = overlay.as_weak();
        let app = app.clone();
        let weak_main = ui.as_weak();
        overlay.on_cancelled(move || {
            if let Some(overlay) = weak_overlay.upgrade() {
                overlay.hide().ok();
            }
            *app.overlay.borrow_mut() = None;
            arm_timer(&app);
            if let Some(ui) = weak_main.upgrade() {
                app.set_status(&ui, t("msg_region_cancelled"));
            }
        });
    }

    app.overlay_then_record.set(then_record);
    if overlay.show().is_err() {
        app.set_status(ui, err_status(t("err_region_show")));
        return;
    }
    // El tamaño ya es el bueno desde `show()`; solo se ancla en la esquina.
    overlay
        .window()
        .set_position(slint::PhysicalPosition::new(0, 0));
    // Textos de la segunda ventana (no comparte el global T de la principal).
    let title: SharedString = t("overlay_title").into();
    overlay.set_window_title(title.clone());
    overlay.set_hint_title(t("overlay_drag").into());
    overlay.set_hint_help(t("overlay_help").into());
    // Segunda ventana del proceso: se fuerza por Win32 para que quede por encima de
    // cualquier otra aplicación (Slint no expone "always on top").
    window::force_front(&title);
    *app.overlay.borrow_mut() = Some(overlay);
}

/// Copia del escritorio para el overlay (BGRA -> RGBA en un `SharedPixelBuffer`).
fn grab_desktop(cfg: &Config) -> Result<(slint::Image, u32, u32)> {
    let mut capturer = Capturer::new(cfg.monitor, false, Target::Full)?;
    let (w, h) = capturer.size();
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    let mut got = false;
    for _ in 0..6 {
        let drain = capturer.drain(&mut buf, 80)?;
        if drain.meta.is_some() {
            got = true;
            break;
        }
    }
    if !got {
        bail!("El escritorio no entregó ningún fotograma para la vista previa");
    }
    // BGRA -> RGBA en el sitio.
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let mut pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    pixels.make_mut_bytes().copy_from_slice(&buf);
    Ok((slint::Image::from_rgba8(pixels), w, h))
}

/// Factor de escala del sistema (1.0 = 96 DPI).
fn dpi_scale() -> f32 {
    use windows::Win32::UI::HiDpi::GetDpiForSystem;
    let dpi = unsafe { GetDpiForSystem() };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

fn save_settings(app: &Rc<AppState>, ui: &AppWindow) {
    let mut next = app.cfg.borrow().clone();
    let result = fill_config(&mut next, ui).and_then(|_| {
        // Fuente de captura + ventana elegida.
        next.capture_source = CaptureSource::from_index(ui.get_s_source_index());
        if next.capture_source == CaptureSource::Window {
            let idx = ui.get_s_window_index();
            let list = app.windows.borrow();
            let chosen = if idx >= 0 {
                list.get(idx as usize)
            } else {
                // Se conserva la ya guardada si sigue viva.
                list.iter().find(|w| w.handle as i64 == next.window_handle)
            };
            match chosen {
                Some(w) => {
                    next.window_handle = w.handle as i64;
                    next.window_title = w.title.clone();
                }
                None => bail!(t("err_choose_window")),
            }
        }
        next.validate()
    });

    match result.and_then(|_| next.save()) {
        Ok(()) => {
            apply_config(ui, &next);
            let rec_vk = hotkeys::vk_from_name(&next.hotkey_record).unwrap_or(0);
            let pause_vk = hotkeys::vk_from_name(&next.hotkey_pause).unwrap_or(0);
            *app.keys.lock().unwrap() = (rec_vk, pause_vk);
            ui.set_rec_folder(next.resolved_output_dir().display().to_string().into());
            *app.cfg.borrow_mut() = next;
            app.set_status(ui, t("msg_settings_saved"));
        }
        Err(e) => {
            // Se restaura la interfaz a lo guardado para que no quede a medias.
            apply_config(ui, &app.cfg.borrow());
            app.set_status(ui, err_status(format!("{e:#}")));
        }
    }
}

fn toggle_record(app: &Rc<AppState>, ui: &AppWindow) {
    if app.rec.borrow().is_some() {
        stop_record(app, ui);
        return;
    }
    // Si un cierre anterior sigue en curso, se ignora la pulsación.
    if app.stop_rx.borrow().is_some() {
        return;
    }
    let cfg = app.cfg.borrow().clone();
    // Grabar una región sin región elegida: primero se pide al usuario.
    if cfg.capture_source == CaptureSource::Region && cfg.region.is_none() {
        open_region_overlay(app, ui, true);
        return;
    }
    // La ventana elegida pudo cerrarse desde que se guardó el ajuste.
    if cfg.capture_source == CaptureSource::Window {
        if let Err(e) = window::ensure_alive(cfg.window_handle, &cfg.window_title) {
            app.set_status(ui, err_status(e));
            return;
        }
    }
    match Recorder::start(&cfg) {
        Ok(rec) => {
            let path = rec.output.display().to_string();
            *app.rec.borrow_mut() = Some(rec);
            ui.set_state("recording".into());
            ui.set_status(tf("msg_recording", &[&path]).into());
        }
        Err(e) => app.set_status(ui, err_status(format!("{e:#}"))),
    }
}

fn stop_record(app: &Rc<AppState>, ui: &AppWindow) {
    let Some(rec) = app.rec.borrow_mut().take() else {
        return;
    };
    ui.set_state("stopping".into());
    ui.set_status(t("msg_closing").into());

    // El join del hilo de captura se hace fuera del hilo de la interfaz,
    // para que la ventana siga respondiendo incluso en el peor caso.
    let (tx, rx) = mpsc::channel();
    *app.stop_rx.borrow_mut() = Some(rx);
    thread::spawn(move || {
        let path = rec.output.display().to_string();
        let elapsed = rec.stop();
        let _ = tx.send((path, elapsed));
    });
}

fn toggle_pause(app: &Rc<AppState>, ui: &AppWindow) {
    let paused = {
        match app.rec.borrow().as_ref() {
            Some(rec) => rec.toggle_pause(),
            None => return,
        }
    };
    ui.set_state(if paused { "paused" } else { "recording" }.into());
    ui.set_status(
        if paused {
            t("msg_paused")
        } else {
            t("msg_recording_short")
        }
        .into(),
    );
}

// ---------------------------------------------------------------------------
// Biblioteca
// ---------------------------------------------------------------------------

/// Escanea la carpeta de salida en un hilo aparte (ffprobe + miniaturas tardan).
fn start_scan(app: &Rc<AppState>, ui: &AppWindow) {
    if app.scanning.get() {
        return;
    }
    app.scanning.set(true);
    ui.set_rec_status(t("msg_scanning").into());
    let dir = app.cfg.borrow().resolved_output_dir();
    let (tx, rx) = mpsc::channel();
    *app.scan_rx.borrow_mut() = Some(rx);
    thread::Builder::new()
        .name("neko-scan".into())
        .spawn(move || {
            // Solo viajan rutas y texto: `slint::Image` no es `Send`, así que las
            // miniaturas se cargan en el hilo de la interfaz.
            let _ = tx.send(library::scan(&dir));
        })
        .ok();
}

fn load_image(path: &std::path::Path) -> Option<slint::Image> {
    slint::Image::load_from_path(path).ok()
}

/// Abre el panel de conversión para un vídeo, con los valores por defecto pedidos:
/// MP4 + H.264, preset lento, GPU activada y bitrate heredado del original.
fn open_convert(app: &Rc<AppState>, ui: &AppWindow, path: &str) {
    let found = app
        .library
        .borrow()
        .iter()
        .find(|e| e.path.to_string_lossy() == path)
        .map(|e| {
            (
                e.path.clone(),
                e.name.clone(),
                e.summary.clone(),
                e.meta.duration_ms,
                e.meta.audio_codec.clone(),
                e.meta.bitrate_kbps,
            )
        });
    let Some((input, name, summary, duration_ms, audio, bitrate)) = found else {
        app.set_status(ui, err_status(t("err_conv_not_found")));
        return;
    };
    if duration_ms == 0 {
        app.set_status(ui, err_status(t("err_conv_no_duration")));
        return;
    }

    ui.set_conv_file_name(name.clone().into());
    ui.set_conv_file_meta(
        format!("{} · {}", summary, library::format_duration(duration_ms)).into(),
    );
    ui.set_conv_codec_index(0);
    ui.set_conv_preset_index(0);
    ui.set_conv_use_gpu(true);
    ui.set_conv_advanced(false);
    ui.set_conv_res_index(0);
    ui.set_conv_fps_index(0);
    // Bitrate de partida: el del archivo original (redondeado a 250 kbps).
    let kbps = ((bitrate as f32 / 250.0).round() * 250.0).clamp(1000.0, 60000.0);
    ui.set_conv_video_kbps(kbps);
    ui.set_conv_audio_index(if audio.is_some() { 0 } else { 4 });
    ui.set_conv_audio_kbps(192.0);
    ui.set_conv_progress(0);
    ui.set_conv_speed("".into());
    ui.set_conv_status("".into());
    sync_containers(app, ui, 0);
    ui.set_conv_container_index(0);

    *app.conv_target.borrow_mut() = Some(ConvTarget {
        path: input.clone(),
        duration_ms,
        audio,
    });
    ui.set_convert_open(true);

    // Si ya se estaba convirtiendo, el panel enseña ese progreso desde el principio.
    let running = app
        .conversions
        .borrow()
        .iter()
        .find(|c| c.input == input)
        .map(|c| (c.progress(), c.speed()));
    match running {
        Some((pct, speed)) => {
            ui.set_conv_running(true);
            ui.set_conv_progress(pct as i32);
            ui.set_conv_speed(format!("x{speed:.2}").into());
            ui.set_conv_status(t("msg_conv_running").into());
        }
        None => {
            ui.set_conv_running(false);
            if let Some(msg) = app.conv_msgs.borrow().get(path) {
                ui.set_conv_status(msg.clone().into());
            }
        }
    }
}

fn close_convert(app: &Rc<AppState>, ui: &AppWindow) {
    *app.conv_target.borrow_mut() = None;
    ui.set_convert_open(false);
    ui.set_conv_running(false);
    ui.set_conv_progress(0);
    ui.set_conv_speed("".into());
    ui.set_conv_status("".into());
}

/// Recalcula la lista de contenedores válidos para el códec elegido.
fn sync_containers(app: &Rc<AppState>, ui: &AppWindow, codec_idx: i32) {
    let _ = app;
    let codec = convert::Codec::from_index(codec_idx);
    let keep = ConvContainer::from_index(ui.get_conv_container_index());
    let list = codec.containers();
    let model: Vec<slint::SharedString> = list.iter().map(|c| c.label().into()).collect();
    ui.set_conv_containers(ModelRc::new(VecModel::from(model)));
    let idx = list.iter().position(|c| *c == keep).unwrap_or(0);
    ui.set_conv_container_index(idx as i32);
    ui.set_conv_gpu_possible(codec.gpu_available());
}

/// Arranca la conversión con lo que haya en el panel.
fn start_convert(app: &Rc<AppState>, ui: &AppWindow) {
    let Some(target) = app.conv_target.borrow().clone() else {
        return;
    };
    if app.conversions.borrow().iter().any(|c| c.input == target.path) {
        ui.set_conv_status(err_status(t("err_conv_in_progress")).into());
        return;
    }

    let container = ConvContainer::from_index(ui.get_conv_container_index());
    let codec = convert::Codec::from_index(ui.get_conv_codec_index());
    if !codec.containers().contains(&container) {
        ui.set_conv_status(err_status(tf("err_conv_container", &[container.label(), codec.label()])).into());
        return;
    }

    // "Copiar" el audio solo vale si el contenedor admite el códec original.
    let mut audio = Audio::from_index(ui.get_conv_audio_index());
    let mut note = String::new();
    if audio == Audio::Copy {
        let ok = target
            .audio
            .as_deref()
            .map(|c| container.accepts_audio(c))
            .unwrap_or(false);
        if !ok {
            audio = if container == ConvContainer::Webm {
                Audio::Opus
            } else {
                Audio::Aac
            };
            note = match target.audio.as_deref() {
                None => " · el vídeo no tiene audio".to_string(),
                Some(c) => format!(" · audio {c} recodificado a {}", container.label()),
            };
        }
    }

    let height = match ui.get_conv_res_index() {
        1 => Some(2160),
        2 => Some(1440),
        3 => Some(1080),
        4 => Some(720),
        5 => Some(480),
        _ => None,
    };
    let fps = match ui.get_conv_fps_index() {
        1 => Some(60),
        2 => Some(30),
        3 => Some(24),
        _ => None,
    };
    let options = Options {
        container,
        codec,
        slow: ui.get_conv_preset_index() == 0,
        use_gpu: ui.get_conv_use_gpu() && codec.gpu_available(),
        height,
        fps,
        video_kbps: ui.get_conv_video_kbps().round() as u32,
        audio,
        audio_kbps: ui.get_conv_audio_kbps().round() as u32,
    };

    match convert::start(&target.path, options.clone(), target.duration_ms, target.audio.as_deref())
    {
        Ok(conv) => {
            app.conv_msgs
                .borrow_mut()
                .remove(&target.path.to_string_lossy().to_string());
            let label = options.label();
            app.conv_ok
                .borrow_mut()
                .remove(&target.path.to_string_lossy().to_string());
            app.conversions.borrow_mut().push(conv);
            ui.set_conv_running(true);
            ui.set_conv_progress(0);
            ui.set_conv_speed("".into());
            ui.set_conv_status(tf("msg_conv_status", &[&label, &note]).into());
            app.set_status(ui, tf("msg_conv_to", &[&label]));
            publish_library(app, ui, true);
        }
        Err(e) => ui.set_conv_status(err_status(format!("{e:#}")).into()),
    }
}

/// Publica la lista en Slint. `force` reconstruye el modelo aunque nada cambiara.
fn publish_library(app: &Rc<AppState>, ui: &AppWindow, force: bool) {
    let running: HashMap<String, (bool, i32, String)> = app
        .conversions
        .borrow()
        .iter()
        .map(|c| {
            let pct = c.progress() as i32;
            (
                c.input.to_string_lossy().to_string(),
                (
                    true,
                    pct,
                    format!("{} % · x{:.2} · {}", pct, c.speed(), c.options.label()),
                ),
            )
        })
        .collect();
    let done = app.conv_msgs.borrow().clone();

    let library = app.library.borrow();
    let mut sig = String::new();
    for e in library.iter() {
        let key = e.path.to_string_lossy().to_string();
        sig.push_str(&key);
        sig.push('|');
        if let Some((_, pct, msg)) = running.get(&key) {
            sig.push_str(msg);
            sig.push_str(&pct.to_string());
        }
        if let Some(msg) = done.get(&key) {
            sig.push_str(msg);
        }
        sig.push(';');
    }
    if !force && *app.model_sig.borrow() == sig {
        return;
    }
    *app.model_sig.borrow_mut() = sig;

    let model: Vec<RecordingEntry> = library
        .iter()
        .map(|e| {
            let key = e.path.to_string_lossy().to_string();
            let (converting, progress, status) = match running.get(&key) {
                Some((c, pct, msg)) => (*c, *pct, msg.clone()),
                None => (
                    false,
                    0,
                    done.get(&key).cloned().unwrap_or_default(),
                ),
            };
            RecordingEntry {
                path: key.into(),
                name: e.name.clone().into(),
                summary: e.summary.clone().into(),
                detail: e.detail.clone().into(),
                thumb: e.image.clone().unwrap_or_default(),
                has_thumb: e.image.is_some(),
                converting,
                progress,
                conv_status: status.into(),
            }
        })
        .collect();

    ui.set_recordings(ModelRc::new(VecModel::from(model)));
}


fn cancel_conversion(app: &Rc<AppState>, ui: &AppWindow, path: &str) {
    for conv in app.conversions.borrow().iter() {
        if conv.input.to_string_lossy() == path {
            conv.cancel();
        }
    }
    app.set_status(ui, t("msg_conv_cancelled"));
}

fn poll_conversions(app: &Rc<AppState>, ui: &AppWindow) {
    if app.conversions.borrow().is_empty() {
        return;
    }
    let mut finished: Vec<(usize, String, String)> = Vec::new();
    {
        let list = app.conversions.borrow();
        for (i, conv) in list.iter().enumerate() {
            let key = conv.input.to_string_lossy().to_string();
            match conv.state() {
                convert::State::Running => {}
                convert::State::Done(ms, out) => {
                    app.conv_ok.borrow_mut().insert(key.clone(), true);
                    finished.push((
                    i,
                    key,
                    tf(
                        "msg_conv_done",
                        &[
                            &format!("{:.1}", ms as f64 / 1000.0),
                            &out.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                        ],
                    ),
                ))
                }
                convert::State::Failed(err) => {
                    app.conv_ok.borrow_mut().insert(key.clone(), false);
                    finished.push((i, key, err_status(err)))
                }
                convert::State::Cancelled => {
                    app.conv_ok.borrow_mut().insert(key.clone(), false);
                    finished.push((i, key, t("msg_conv_cancelled")))
                }
            }
        }
    }

    let mut rescan = false;
    for (_, key, msg) in &finished {
        app.conv_msgs.borrow_mut().insert(key.clone(), msg.clone());
        rescan = true;
    }
    if !finished.is_empty() {
        // Se quitan del vector de atrás hacia delante para no mover índices.
        let mut idx: Vec<usize> = finished.iter().map(|(i, _, _)| *i).collect();
        idx.sort_unstable();
        idx.reverse();
        for i in idx {
            app.conversions.borrow_mut().remove(i);
        }
        app.set_status(
            ui,
            finished
                .last()
                .map(|(_, _, m)| m.clone())
                .unwrap_or_default(),
        );
    }

    publish_library(app, ui, false);
    if rescan {
        start_scan(app, ui);
    }

    // Panel de conversión abierto: se refresca con el mismo tick que las tarjetas.
    if ui.get_convert_open() {
        let key = app
            .conv_target
            .borrow()
            .as_ref()
            .map(|t| t.path.to_string_lossy().to_string());
        if let Some(key) = key {
            let running = app
                .conversions
                .borrow()
                .iter()
                .find(|c| c.input.to_string_lossy() == key)
                .map(|c| (c.progress(), c.speed()));
            match running {
                Some((pct, speed)) => {
                    ui.set_conv_running(true);
                    ui.set_conv_progress(pct as i32);
                    ui.set_conv_speed(format!("x{speed:.2}").into());
                }
                None => {
                    if ui.get_conv_running() {
                        ui.set_conv_running(false);
                        if let Some(msg) = app.conv_msgs.borrow().get(&key) {
                            ui.set_conv_status(msg.clone().into());
                            if app.conv_ok.borrow().get(&key).copied().unwrap_or(false) {
                                ui.set_conv_progress(100);
                            }
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Configuración -> interfaz
// ---------------------------------------------------------------------------

/// Vuelca la configuración a los campos de la interfaz.
fn apply_config(ui: &AppWindow, cfg: &Config) {
    ui.set_accent_color(hex_to_color(&cfg.accent()));

    let fps_index = match FPS_PRESETS.iter().position(|&v| v == cfg.fps) {
        Some(i) => i as i32,
        None => {
            ui.set_s_fps_custom(cfg.fps.to_string().into());
            FPS_PRESETS.len() as i32
        }
    };
    ui.set_s_fps_index(fps_index);

    let res_index = match RES_PRESETS
        .iter()
        .position(|&(w, h)| w == cfg.width && h == cfg.height)
    {
        Some(i) => i as i32,
        None => {
            ui.set_s_res_custom(format!("{}x{}", cfg.width, cfg.height).into());
            RES_PRESETS.len() as i32
        }
    };
    ui.set_s_res_index(res_index);

    let br_index = match BITRATE_PRESETS.iter().position(|&v| v == cfg.bitrate_mbps) {
        Some(i) => i as i32,
        None => {
            ui.set_s_bitrate_custom(cfg.bitrate_mbps.to_string().into());
            BITRATE_PRESETS.len() as i32
        }
    };
    ui.set_s_bitrate_index(br_index);

    ui.set_s_codec_index(cfg.codec.index());
    ui.set_s_container_index(cfg.container.index());
    ui.set_s_preset_index(if cfg.preset == "p6" { 0 } else { 1 });
    ui.set_s_cq_enabled(cfg.rate_mode == RateMode::Cq);
    ui.set_s_cq(cfg.cq.to_string().into());
    ui.set_s_output_dir(cfg.output_dir.clone().into());
    ui.set_s_audio_desktop(cfg.capture_audio_desktop);
    ui.set_s_audio_mic(cfg.capture_audio_mic);
    ui.set_s_device_desktop(cfg.desktop_audio_device.clone().into());
    ui.set_s_device_mic(cfg.mic_audio_device.clone().into());
    ui.set_s_hotkey_record(cfg.hotkey_record.clone().into());
    ui.set_s_hotkey_pause(cfg.hotkey_pause.clone().into());
    ui.set_s_record_cursor(cfg.record_cursor);
    ui.set_s_system_accent(cfg.use_system_accent);
    ui.set_s_accent_color(cfg.accent_color.clone().into());
    ui.set_s_source_index(cfg.capture_source.index());

    // Región guardada.
    match cfg.region {
        Some([x, y, w, h]) => {
            ui.set_s_has_region(true);
            ui.set_s_region_text(format!("{w}x{h}").into());
            ui.set_s_region_detail(
                tf(
                    "msg_region_px",
                    &[&w.to_string(), &h.to_string(), &x.to_string(), &y.to_string()],
                )
                .into(),
            );
        }
        None => {
            ui.set_s_has_region(false);
            ui.set_s_region_text(t("msg_region_none").into());
            ui.set_s_region_detail(t("msg_region_none_detail").into());
        }
    }

    // Etiqueta grande de la vista previa.
    ui.set_source_label(
        match cfg.capture_source {
            CaptureSource::Full => t("source_full"),
            CaptureSource::Region => match cfg.region {
                Some([_, _, w, h]) => tf("source_region_size", &[&w.to_string(), &h.to_string()]),
                None => t("source_region"),
            },
            CaptureSource::Window => {
                if cfg.window_title.is_empty() {
                    t("source_window")
                } else {
                    tf("source_window_title", &[&cfg.window_title.to_uppercase()])
                }
            }
        }
        .into(),
    );

    ui.set_hotkey_hint(
        tf(
            "hotkey_hint",
            &[&cfg.hotkey_record, &cfg.hotkey_pause],
        )
        .into(),
    );
}

/// Lee los ajustes desde las propiedades de la interfaz.
fn fill_config(cfg: &mut Config, ui: &AppWindow) -> Result<()> {
    let fps_idx = ui.get_s_fps_index();
    let fps_custom = ui.get_s_fps_custom();
    let res_idx = ui.get_s_res_index();
    let res_custom = ui.get_s_res_custom();
    let br_idx = ui.get_s_bitrate_index();
    let br_custom = ui.get_s_bitrate_custom();
    let cq_value = ui.get_s_cq();
    let out_dir = ui.get_s_output_dir();

    // FPS
    cfg.fps = if fps_idx >= 0 && (fps_idx as usize) < FPS_PRESETS.len() {
        FPS_PRESETS[fps_idx as usize]
    } else {
        fps_custom
            .trim()
            .parse::<u32>()
            .map_err(|_| anyhow!(tf("err_fps", &[&fps_custom])))?
    };

    // Resolución
    if res_idx >= 0 && (res_idx as usize) < RES_PRESETS.len() {
        let (w, h) = RES_PRESETS[res_idx as usize];
        cfg.width = w;
        cfg.height = h;
    } else {
        let raw = res_custom.trim().to_lowercase().replace(' ', "");
        let (w, h) = raw.split_once('x').ok_or_else(|| {
            anyhow!(tf("err_res", &[&res_custom]))
        })?;
        cfg.width = w.parse().map_err(|_| anyhow!(tf("err_width", &[w])))?;
        cfg.height = h.parse().map_err(|_| anyhow!(tf("err_height", &[h])))?;
    }

    // Bitrate / calidad
    if br_idx >= 0 && (br_idx as usize) < BITRATE_PRESETS.len() {
        cfg.bitrate_mbps = BITRATE_PRESETS[br_idx as usize];
    } else {
        cfg.bitrate_mbps = br_custom
            .trim()
            .parse::<u32>()
            .map_err(|_| anyhow!(tf("err_bitrate", &[&br_custom])))?;
    }
    cfg.rate_mode = if ui.get_s_cq_enabled() {
        cfg.cq = cq_value
            .trim()
            .parse::<u32>()
            .map_err(|_| anyhow!(tf("err_cq", &[&cq_value])))?;
        RateMode::Cq
    } else {
        RateMode::Bitrate
    };

    cfg.codec = Codec::from_index(ui.get_s_codec_index());
    cfg.container = Container::from_index(ui.get_s_container_index());
    cfg.preset = if ui.get_s_preset_index() == 0 { "p6" } else { "p7" }.to_string();

    let dir = out_dir.trim();
    cfg.output_dir = if dir.is_empty() {
        Config::default().output_dir
    } else {
        dir.to_string()
    };

    cfg.capture_audio_desktop = ui.get_s_audio_desktop();
    cfg.capture_audio_mic = ui.get_s_audio_mic();
    cfg.desktop_audio_device = ui.get_s_device_desktop().trim().to_string();
    cfg.mic_audio_device = ui.get_s_device_mic().trim().to_string();

    cfg.record_cursor = ui.get_s_record_cursor();
    cfg.use_system_accent = ui.get_s_system_accent();
    let accent = ui.get_s_accent_color();
    let accent = accent.trim();
    cfg.accent_color = if accent.is_empty() {
        Config::default().accent_color
    } else {
        accent.to_string()
    };

    let hk1 = ui.get_s_hotkey_record().trim().to_uppercase();
    let hk2 = ui.get_s_hotkey_pause().trim().to_uppercase();
    if hk1.is_empty() || hk2.is_empty() {
        bail!(t("err_hotkeys"));
    }
    cfg.hotkey_record = hk1;
    cfg.hotkey_pause = hk2;

    // Idioma: índice 0 = automático (idioma de Windows).
    let lang = ui.get_s_language_index();
    cfg.language = if lang <= 0 {
        String::new()
    } else {
        i18n::LOCALES
            .get((lang - 1) as usize)
            .map(|l| l.code.to_string())
            .unwrap_or_default()
    };

    Ok(())
}

fn hex_to_color(hex: &str) -> slint::Color {
    let h = hex.trim().trim_start_matches('#');
    if h.len() == 6 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        ) {
            return slint::Color::from_rgb_u8(r, g, b);
        }
    }
    slint::Color::from_rgb_u8(0xff, 0x7a, 0x45)
}

fn format_hms(ms: u64) -> String {
    let total = ms / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        (total % 3600) / 60,
        total % 60
    )
}
