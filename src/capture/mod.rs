// Captura de pantalla mediante DXGI Desktop Duplication API.
//
// Es la ruta de menor sobrecarga en Windows: la composición del escritorio ya está
// en una textura D3D11, así que no hay que hacer "grab" de ventanas ni ganchos (hooks).
// El hilo de captura copia la textura a una staging texture y vuelca los píxeles BGRA
// empaquetados en un buffer de envío hacia FFmpeg.
//
// Pacing: DXGI coalesce las presentaciones que no consumimos, así que tras cada
// `AcquireNextFrame` se drena la cola y solo se copia la imagen MÁS RECIENTE. El
// escritorio solo entrega contenido nuevo cuando algo cambia de verdad, y cada
// entrega trae su propio `LastPresentTime` (ticks de QPC), que es el timestamp real
// del frame: se usa para el reloj de la grabación y para descartar entregas fuera
// de orden. Nunca se inventa un frame duplicando el anterior.
//
// Recorte: la duplicación SIEMPRE entrega el monitor completo, así que una región o
// una ventana se recortan en la GPU con `CopySubresourceRegion` hacia texturas del
// tamaño de la región. Ni una copia de píxeles de más: a 4K grabando una ventana de
// 800x600 solo viajan por la CPU los bytes de esa ventana. Los `dirty rects` de DXGI
// deciden si el frame afecta a la zona elegida; si no la toca, el frame se salta.
//
// Cursor: la imagen del escritorio NO incluye el puntero; DXGI lo entrega aparte
// (`PointerPosition` + `PointerShapeBuffer`). Mientras el escritorio está quieto solo
// llegan entregas de puntero (`LastPresentTime == 0`), que aquí ya no se ignoran:
// actualizan posición y forma sin producir un frame de vídeo. En cada frame real el
// cursor se compone sobre la textura en GPU (ver `cursor.rs`), restándole el origen
// de la región y descartándolo si cae fuera de ella.

mod cursor;

use anyhow::{anyhow, bail, Result};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Resource,
    ID3D11ShaderResourceView, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_POINTER_SHAPE_INFO,
};

use crate::window::{self, Rect, WindowState};
use cursor::{CursorComposer, CursorRect, CursorShape};

/// Qué parte del monitor se graba.
#[derive(Clone, Copy, Debug)]
pub enum Target {
    /// Monitor entero.
    Full,
    /// Rectángulo fijo del escritorio.
    Region(Rect),
    /// Ventana seguida por su HWND.
    Window(i64),
}

/// Metadatos de un frame entregado por el escritorio.
#[derive(Clone, Copy, Debug)]
pub struct FrameMeta {
    /// `FrameInfo.LastPresentTime`: tick de QPC (100 ns) de la presentación real.
    pub present_qpc: i64,
}

/// Resultado de drenar la cola de DXGI.
#[derive(Clone, Copy, Debug, Default)]
pub struct Drain {
    /// Frames que presentó el escritorio (suma de `AccumulatedFrames`).
    pub delivered: u32,
    /// Frames que quedaron obsoletos porque ya había uno más nuevo o porque DXGI
    /// los había coalescido dentro de una imagen posterior (late-drop).
    pub superseded: u32,
    /// Entregas sin presentación (solo cambió el puntero): no hay contenido nuevo.
    pub pointer_only: u32,
    /// Frames reales en los que se compuso el cursor del ratón.
    pub cursor: u32,
    /// Frames reales cuyo `dirty rect` no tocaba la región/ventana: no se copiaron.
    pub skipped: u32,
    /// La imagen más reciente ya está copiada en el buffer (None = sin contenido nuevo).
    pub meta: Option<FrameMeta>,
}

/// Estado del puntero que DXGI entrega fuera de la imagen.
#[derive(Default)]
struct Pointer {
    shape: Option<CursorShape>,
    /// La forma cambió y aún no se ha subido a la GPU.
    shape_dirty: bool,
    /// Esquina superior izquierda de la forma, relativa a la salida capturada.
    pos: (i32, i32),
    visible: bool,
    /// Buffer reutilizado para `GetFramePointerShape` (evita reservar por frame).
    buf: Vec<u8>,
}

pub struct Capturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput,
    duplication: IDXGIOutputDuplication,
    /// Ping-pong: mientras la CPU lee una staging texture, la próxima copia de GPU
    /// va a la otra. Así la lectura de CPU nunca espera a la copia recién lanzada.
    staging: [ID3D11Texture2D; 2],
    staging_idx: usize,
    /// Tamaño REAL del monitor (todas las coordenadas de `Rect` son de este espacio).
    width: u32,
    height: u32,
    /// Tamaño de SALIDA (región recortada). Constante durante toda la grabación:
    /// es lo que FFmpeg recibe con `-s` y nunca cambia a mitad de archivo.
    out_w: u32,
    out_h: u32,
    monitor: u32,
    target: Target,
    /// Ajuste "Grabar puntero del ratón".
    record_cursor: bool,
    pointer: Pointer,
    /// Composición del cursor en GPU (solo si `record_cursor`).
    composer: Option<CursorComposer>,
    /// Textura con el recorte del escritorio que lee el shader (SRV + RTV para poder
    /// limpiarla a negro cuando la ventana es más pequeña que el lienzo).
    work_tex: Option<ID3D11Texture2D>,
    work_srv: Option<ID3D11ShaderResourceView>,
    work_rtv: Option<ID3D11RenderTargetView>,
    /// Textura destino donde se dibuja el cursor antes de copiarla a la staging.
    dst_tex: Option<ID3D11Texture2D>,
    dst_rtv: Option<ID3D11RenderTargetView>,
    /// Buffer reutilizado para `GetFrameDirtyRects`.
    dirty_buf: Vec<RECT>,
}

impl Capturer {
    /// Crea el dispositivo D3D11 y la duplicación del monitor indicado (0 = principal).
    /// `record_cursor` activa la composición del puntero en GPU.
    pub fn new(monitor: u32, record_cursor: bool, target: Target) -> Result<Self> {
        unsafe {
            // Sin adaptador explícito: D3D11 elige la GPU principal del sistema.
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL_11_0;

            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )
            .map_err(|e| anyhow!("D3D11CreateDevice falló: {e}"))?;

            let device =
                device.ok_or_else(|| anyhow!("Windows no devolvió un dispositivo D3D11"))?;
            let context =
                context.ok_or_else(|| anyhow!("Windows no devolvió un contexto D3D11"))?;
            Self::create_from_existing(device, context, monitor, record_cursor, target)
        }
    }

    unsafe fn create_from_existing(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        monitor: u32,
        record_cursor: bool,
        target: Target,
    ) -> Result<Self> {
        let dxgi_device: IDXGIDevice = device.cast()?;
        let adapter: IDXGIAdapter = dxgi_device.GetAdapter()?;
        let output: IDXGIOutput = adapter
            .EnumOutputs(monitor)
            .map_err(|e| anyhow!("No se encontró el monitor {monitor}: {e}"))?;

        let desc = output.GetDesc()?;
        let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32;
        let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32;
        if width == 0 || height == 0 {
            bail!("El monitor {monitor} reporta un tamaño de 0x0");
        }

        let output1: IDXGIOutput1 = output.cast()?;
        let duplication = output1
            .DuplicateOutput(&device)
            .map_err(|e| anyhow!("DuplicateOutput falló (¿otra app ya duplica la pantalla?): {e}"))?;

        // Tamaño de salida según la fuente elegida. Se calcula UNA vez: si la ventana
        // cambia de tamaño durante la grabación se reencuadra con letterbox dentro de
        // este mismo lienzo (el encoder no se reconfigura nunca a mitad de archivo).
        let desktop = Rect {
            left: 0,
            top: 0,
            width,
            height,
        };
        let wanted = match target {
            Target::Full => desktop,
            Target::Region(r) => r.intersect(&desktop).ok_or_else(|| {
                anyhow!("La región elegida está fuera del monitor {monitor}; vuelve a definirla")
            })?,
            Target::Window(h) => window::rect_of(h)
                .and_then(|r| r.intersect(&desktop))
                .ok_or_else(|| {
                    anyhow!("La ventana elegida no está visible sobre el monitor {monitor}")
                })?,
        };
        // Tamaño par: NVENC codifica NV12 y no admite dimensiones impares.
        let out_w = (wanted.width & !1).max(2);
        let out_h = (wanted.height & !1).max(2);

        let staging = [
            Self::create_staging(&device, out_w, out_h)?,
            Self::create_staging(&device, out_w, out_h)?,
        ];

        // El compositor solo se crea si el ajuste está activo: sin cursor no se paga
        // ningún pase de GPU extra.
        let composer = if record_cursor {
            Some(CursorComposer::new(&device, &context)?)
        } else {
            None
        };

        Ok(Self {
            device,
            context,
            output,
            duplication,
            staging,
            staging_idx: 0,
            width,
            height,
            out_w,
            out_h,
            monitor,
            target,
            record_cursor,
            pointer: Pointer::default(),
            composer,
            work_tex: None,
            work_srv: None,
            work_rtv: None,
            dst_tex: None,
            dst_rtv: None,
            dirty_buf: Vec::new(),
        })
    }

    unsafe fn create_staging(
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|e| anyhow!("No se pudo crear la staging texture: {e}"))?;
        texture.ok_or_else(|| anyhow!("CreateTexture2D no devolvió textura"))
    }

    /// Textura de trabajo para recorte/composición.
    unsafe fn create_work_texture(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        bind: u32,
    ) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture: Option<ID3D11Texture2D> = None;
        device
            .CreateTexture2D(&desc, None, Some(&mut texture))
            .map_err(|e| anyhow!("No se pudo crear la textura de composición: {e}"))?;
        texture.ok_or_else(|| anyhow!("CreateTexture2D no devolvió textura de composición"))
    }

    /// Crea (una sola vez) las texturas y vistas del compositor.
    unsafe fn ensure_targets(&mut self) -> Result<()> {
        if self.work_tex.is_some() {
            return Ok(());
        }
        let work = Self::create_work_texture(
            &self.device,
            self.out_w,
            self.out_h,
            (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        )?;
        let dst = Self::create_work_texture(
            &self.device,
            self.out_w,
            self.out_h,
            D3D11_BIND_RENDER_TARGET.0 as u32,
        )?;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        self.device
            .CreateShaderResourceView(&work, None, Some(&mut srv))?;
        let srv = srv.ok_or_else(|| anyhow!("CreateShaderResourceView no devolvió vista"))?;
        let mut work_rtv: Option<ID3D11RenderTargetView> = None;
        self.device
            .CreateRenderTargetView(&work, None, Some(&mut work_rtv))?;
        let work_rtv =
            work_rtv.ok_or_else(|| anyhow!("CreateRenderTargetView no devolvió vista"))?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        self.device.CreateRenderTargetView(&dst, None, Some(&mut rtv))?;
        let rtv = rtv.ok_or_else(|| anyhow!("CreateRenderTargetView no devolvió vista"))?;
        self.work_tex = Some(work);
        self.work_srv = Some(srv);
        self.work_rtv = Some(work_rtv);
        self.dst_tex = Some(dst);
        self.dst_rtv = Some(rtv);
        Ok(())
    }

    /// Tamaño de la salida capturada (región/ventana recortada). Constante.
    pub fn size(&self) -> (u32, u32) {
        (self.out_w, self.out_h)
    }

    /// Rectángulo de origen actual, ya recortado al monitor, y tamaño de copia
    /// (nunca mayor que el lienzo de salida).
    fn copy_region(&self) -> Option<(Rect, u32, u32)> {
        let desktop = Rect {
            left: 0,
            top: 0,
            width: self.width,
            height: self.height,
        };
        let wanted = match self.target {
            Target::Full => desktop,
            Target::Region(r) => r,
            Target::Window(h) => window::rect_of(h)?,
        };
        let src = wanted.intersect(&desktop)?;
        let copy_w = src.width.min(self.out_w);
        let copy_h = src.height.min(self.out_h);
        if copy_w == 0 || copy_h == 0 {
            return None;
        }
        Some((src, copy_w, copy_h))
    }

    /// Estado de la ventana seguida (para que el hilo avise a la interfaz).
    pub fn window_state(&self) -> Option<WindowState> {
        match self.target {
            Target::Window(h) => Some(window::state(h)),
            _ => None,
        }
    }

    /// Recrea la duplicación cuando Windows la invalida (cambio de resolución,
    /// bloqueo de sesión, activación de HDR, etc.).
    fn rebuild(&mut self) -> Result<()> {
        unsafe {
            let dxgi_device: IDXGIDevice = self.device.cast()?;
            let adapter: IDXGIAdapter = dxgi_device.GetAdapter()?;
            self.output = adapter.EnumOutputs(self.monitor)?;
            let output1: IDXGIOutput1 = self.output.cast()?;
            self.duplication = output1.DuplicateOutput(&self.device)?;
            let desc = self.output.GetDesc()?;
            let w = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32;
            let h = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32;
            // El lienzo de salida es fijo; solo cambia el escritorio de origen, así
            // que basta con actualizar las dimensiones del monitor.
            self.width = w;
            self.height = h;
            Ok(())
        }
    }

    /// Guarda forma y posición del puntero que llegan con cada entrega de DXGI.
    ///
    /// Se llama también en las entregas "solo de puntero" (`LastPresentTime == 0`):
    /// esas entregas no producen vídeo, pero sí mantienen al día el cursor.
    unsafe fn update_pointer(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) {
        // `PointerPosition` solo es válido cuando hubo actualización del ratón.
        if info.LastMouseUpdateTime != 0 {
            self.pointer.pos = (
                info.PointerPosition.Position.x,
                info.PointerPosition.Position.y,
            );
            self.pointer.visible = info.PointerPosition.Visible.as_bool();
        }

        if info.PointerShapeBufferSize == 0 {
            return;
        }
        let size = info.PointerShapeBufferSize as usize;
        if self.pointer.buf.len() < size {
            self.pointer.buf.resize(size, 0);
        }
        let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        let mut needed = 0u32;
        let result = self.duplication.GetFramePointerShape(
            size as u32,
            self.pointer.buf.as_mut_ptr() as *mut std::ffi::c_void,
            &mut needed,
            &mut shape_info,
        );
        if result.is_err() {
            return;
        }

        let kind = shape_info.Type;
        if kind != cursor::SHAPE_MONO
            && kind != cursor::SHAPE_COLOR
            && kind != cursor::SHAPE_MASKED_COLOR
        {
            return;
        }
        let data = self.pointer.buf[..size.min(needed.max(size as u32) as usize)].to_vec();
        self.pointer.shape = Some(CursorShape::from_dxgi(
            kind,
            shape_info.Width,
            shape_info.Height,
            shape_info.Pitch,
            data,
        ));
        // `shape_info.HotSpot` no se usa: Windows dibuja la forma con su esquina
        // superior izquierda en `PointerPosition`, no en el punto activo.
        self.pointer.shape_dirty = true;
    }

    /// ¿Algún `dirty rect` del frame toca la zona que se está grabando?
    ///
    /// Con la pantalla completa siempre se copia (el escritorio es la zona). Grabando
    /// una ventana o una región, un frame que solo cambió fuera de ella no aporta nada
    /// y se ahorra la copia y el envío a FFmpeg.
    unsafe fn dirty_hits(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, src: &Rect) -> Result<bool> {
        if info.TotalMetadataBufferSize == 0 {
            // Sin metadatos no se puede saber: se copia por seguridad.
            return Ok(true);
        }
        let rect_size = std::mem::size_of::<RECT>();
        let mut needed = 0u32;
        let mut rects = std::mem::take(&mut self.dirty_buf);
        rects.resize(
            (info.TotalMetadataBufferSize as usize / rect_size).max(1) + 1,
            RECT::default(),
        );

        // `GetFrameDirtyRects(bytes del buffer, pBuffer, &tamaño requerido)`.
        let mut ok = self
            .duplication
            .GetFrameDirtyRects(
                (rects.len() * rect_size) as u32,
                rects.as_mut_ptr(),
                &mut needed,
            )
            .is_ok();
        if needed as usize > rects.len() * rect_size {
            // Buffer corto: Windows dice cuánto necesita.
            rects.resize(needed as usize / rect_size + 1, RECT::default());
            ok = self
                .duplication
                .GetFrameDirtyRects(
                    (rects.len() * rect_size) as u32,
                    rects.as_mut_ptr(),
                    &mut needed,
                )
                .is_ok();
        }
        let result = match ok {
            true => {
                let count = (needed as usize / rect_size).min(rects.len());
                let mut hit = false;
                for r in &rects[..count] {
                    let dirty = Rect {
                        left: r.left,
                        top: r.top,
                        width: (r.right - r.left).max(0) as u32,
                        height: (r.bottom - r.top).max(0) as u32,
                    };
                    if dirty.intersect(src).is_some() {
                        hit = true;
                        break;
                    }
                }
                Ok(hit)
            }
            // Un fallo aquí degrada el ahorro, no la corrección: se copia el frame.
            false => Ok(true),
        };
        self.dirty_buf = rects;
        result
    }

    /// Drena la cola de la duplicación y deja en `buf` SOLO la imagen más reciente.
    ///
    /// * `wait_ms` es la espera máxima del primer `AcquireNextFrame` (los siguientes
    ///   son con timeout 0, para vaciar lo que ya esté disponible).
    /// * Los frames que DXGI había acumulado de más se descartan sin copiarlos y se
    ///   contabilizan en `Drain::superseded`.
    /// * Si no hay contenido nuevo (escritorio estático o solo se movió el puntero),
    ///   `Drain::meta` es `None` y `buf` queda intacto.
    pub fn drain(&mut self, buf: &mut [u8], wait_ms: u32) -> Result<Drain> {
        let mut out = Drain::default();
        let mut wait = wait_ms;

        loop {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;

            unsafe {
                match self
                    .duplication
                    .AcquireNextFrame(wait, &mut info, &mut resource)
                {
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => break,
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                        // El escritorio cambió: se reconstruye y se sigue.
                        self.rebuild()?;
                        break;
                    }
                    Err(e) => bail!("AcquireNextFrame falló: {e}"),
                }
            }
            out.delivered += info.AccumulatedFrames.max(1);

            // Forma y posición del cursor primero: llegan en cualquier entrega, incluso
            // en las que no traen imagen nueva.
            unsafe {
                self.update_pointer(&info);
            }

            let Some(resource) = resource else {
                unsafe {
                    let _ = self.duplication.ReleaseFrame();
                }
                break;
            };

            // Backlog: `AccumulatedFrames > 1` significa que ya hay una imagen más
            // nueva esperando. Se suelta esta sin copiarla (late-drop) y se vuelve
            // a pedir, de modo que solo se paga una copia por frame entregado.
            if info.AccumulatedFrames > 1 {
                unsafe {
                    let _ = self.duplication.ReleaseFrame();
                }
                out.superseded += info.AccumulatedFrames;
                wait = 0;
                continue;
            }

            // Sin presentación: solo se movió el puntero y la imagen es idéntica.
            // El cursor ya se actualizó arriba, pero no se genera vídeo.
            if info.LastPresentTime == 0 {
                unsafe {
                    let _ = self.duplication.ReleaseFrame();
                }
                out.pointer_only += 1;
                wait = 0;
                continue;
            }

            // Recorte a la zona elegida y filtro por dirty rects.
            let region = self.copy_region();
            let skipped = match region {
                None => false,
                Some((src, _, _)) => match unsafe { self.dirty_hits(&info, &src) } {
                    Ok(hit) => !hit,
                    Err(_) => false,
                },
            };

            let copied = unsafe {
                match (region, skipped) {
                    (Some((src, w, h)), false) => match resource.cast::<ID3D11Texture2D>() {
                        Ok(texture) => self.copy_frame(&texture, src, w, h, buf),
                        Err(e) => Err(anyhow!("El frame de DXGI no es una textura 2D: {e}")),
                    },
                    _ => Ok(None),
                }
            };
            // La imagen del escritorio solo es válida mientras el frame no se libera.
            unsafe {
                let _ = self.duplication.ReleaseFrame();
            }
            let outcome = copied?;
            match outcome {
                Some(true) => out.cursor += 1,
                Some(false) => {}
                None => {
                    // Fuera de la zona elegida (o ventana sin rectángulo válido).
                    out.skipped += 1;
                    wait = 0;
                    continue;
                }
            }
            // Si DXGI había coalescido varios presents en esta imagen, los anteriores
            // se perdieron: son late-drops para el conteo.
            out.superseded += info.AccumulatedFrames.saturating_sub(1);
            out.meta = Some(FrameMeta {
                present_qpc: info.LastPresentTime,
            });
            // Puede haber llegado otra imagen mientras copiábamos: se intenta drenar.
            wait = 0;
        }

        Ok(out)
    }

    /// Copia el recorte del escritorio a una staging texture (ping-pong) y vuelca sus
    /// filas empaquetadas en `buf`.
    ///
    /// Devuelve `Some(true)` si se compuso el cursor, `Some(false)` si el frame se
    /// copió sin cursor y `None` si no había nada que copiar.
    unsafe fn copy_frame(
        &mut self,
        texture: &ID3D11Texture2D,
        src: Rect,
        copy_w: u32,
        copy_h: u32,
        buf: &mut [u8],
    ) -> Result<Option<bool>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);

        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            bail!(
                "Formato de pantalla no soportado ({:?}). Desactiva HDR o el modo de 10 bits.",
                desc.Format
            );
        }
        // El escritorio cambió de tamaño: solo importan las dimensiones del origen.
        if desc.Width != self.width || desc.Height != self.height {
            self.width = desc.Width;
            self.height = desc.Height;
        }

        // Ping-pong: se alterna la textura de destino en cada frame.
        self.staging_idx ^= 1;
        let src_res: ID3D11Resource = texture.cast()?;
        let partial = copy_w != self.out_w || copy_h != self.out_h;

        // Caja de origen en coordenadas del escritorio (right/bottom son exclusivos).
        let src_box = D3D11_BOX {
            left: src.left as u32,
            top: src.top as u32,
            front: 0,
            right: src.left as u32 + copy_w,
            bottom: src.top as u32 + copy_h,
            back: 1,
        };

        // Composición del cursor: la imagen del escritorio llega sin puntero.
        let composed = self.record_cursor && self.composer.is_some();

        if composed {
            self.ensure_targets()?;
            let work_res: ID3D11Resource = self.work_tex.as_ref().unwrap().cast()?;
            let dst_res: ID3D11Resource = self.dst_tex.as_ref().unwrap().cast()?;

            // Ventana más pequeña que el lienzo: el resto queda negro.
            if partial {
                self.context.ClearRenderTargetView(
                    self.work_rtv.as_ref().unwrap(),
                    &[0.0, 0.0, 0.0, 1.0],
                );
            }
            self.context.CopySubresourceRegion(
                &work_res,
                0,
                0,
                0,
                0,
                Some(&src_res),
                0,
                Some(&src_box),
            );
            self.context.CopyResource(&dst_res, &work_res);

            // El shader lee el fondo de `work` y escribe en `dst` (no se puede leer y
            // escribir la misma textura).
            let drew = self.compose_cursor(src)?;
            if !drew {
                // Sin cursor que pintar se usa la copia ya hecha en `dst`.
            }
            let staging_res: ID3D11Resource = self.staging[self.staging_idx].cast()?;
            self.context.CopyResource(&staging_res, &dst_res);
            self.context.Flush();
            self.pack_rows(&staging_res, buf, copy_w, copy_h)?;
            return Ok(Some(drew));
        }

        let staging = &self.staging[self.staging_idx];
        let staging_res: ID3D11Resource = staging.cast()?;
        self.context.CopySubresourceRegion(
            &staging_res,
            0,
            0,
            0,
            0,
            Some(&src_res),
            0,
            Some(&src_box),
        );
        // Map sobre staging ya es síncrono, pero Flush fuerza el envío del comando
        // a la GPU para que la copia arranque antes del Map (y no después).
        self.context.Flush();
        self.pack_rows(&staging_res, buf, copy_w, copy_h)?;
        Ok(Some(false))
    }

    /// Vuelca la staging texture a `buf` con filas compactas (sin el padding de GPU).
    unsafe fn pack_rows(
        &self,
        staging_res: &ID3D11Resource,
        buf: &mut [u8],
        copy_w: u32,
        copy_h: u32,
    ) -> Result<()> {
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.context
            .Map(staging_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| anyhow!("Map de la staging texture falló: {e}"))?;

        let result = (|| -> Result<()> {
            let row_bytes = (self.out_w * 4) as usize;
            let copy_row_bytes = (copy_w * 4) as usize;
            let needed = row_bytes * self.out_h as usize;
            if buf.len() < needed {
                bail!(
                    "El buffer de captura es demasiado pequeño ({} < {})",
                    buf.len(),
                    needed
                );
            }
            let partial = copy_w != self.out_w || copy_h != self.out_h;
            if partial {
                // Letterbox: fuera del recorte copiado se ve negro.
                buf[..needed].fill(0);
            }
            let src = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            // Copia fila a fila: la staging tiene pitch alineado, el pipe no.
            for y in 0..copy_h as usize {
                std::ptr::copy_nonoverlapping(
                    src.add(y * pitch),
                    buf.as_mut_ptr().add(y * row_bytes),
                    copy_row_bytes,
                );
            }
            Ok(())
        })();

        self.context.Unmap(staging_res, 0);
        result
    }

    /// Dibuja el cursor encima de `dst_tex`, que ya contiene el recorte (`src` es la
    /// posición de ese recorte en coordenadas del escritorio).
    /// Devuelve `false` si no había nada que dibujar (cursor oculto, sin forma o
    /// completamente fuera de la región grabada).
    unsafe fn compose_cursor(&mut self, src: Rect) -> Result<bool> {
        if self.composer.is_none() || !self.pointer.visible {
            return Ok(false);
        }
        let Some(shape) = self.pointer.shape.as_ref() else {
            return Ok(false);
        };
        // PointerPosition viene en coordenadas del MONITOR completo: se le resta el
        // origen de la región para llevarlo al espacio de la textura de salida.
        let rect = CursorRect::clipped(
            self.pointer.pos.0 - src.left,
            self.pointer.pos.1 - src.top,
            shape.width,
            shape.height,
            self.out_w,
            self.out_h,
        );
        let Some(rect) = rect else {
            return Ok(false);
        };

        if self.pointer.shape_dirty {
            let shape = self.pointer.shape.clone().unwrap();
            self.composer.as_mut().unwrap().upload(&shape)?;
            self.pointer.shape_dirty = false;
        }

        let shape = self.pointer.shape.as_ref().unwrap();
        self.composer.as_ref().unwrap().compose(
            self.work_srv.as_ref().unwrap(),
            self.dst_rtv.as_ref().unwrap(),
            rect,
            shape,
            self.out_w,
            self.out_h,
        )?;
        Ok(true)
    }
}

/// Frecuencia del contador de rendimiento (ticks por segundo). `LastPresentTime`
/// viene en las mismas unidades que `QueryPerformanceCounter`.
pub fn qpc_freq() -> i64 {
    use windows::Win32::System::Performance::QueryPerformanceFrequency;
    let mut freq = 0i64;
    unsafe {
        let _ = QueryPerformanceFrequency(&mut freq);
    }
    if freq > 0 {
        freq
    } else {
        10_000_000
    }
}

/// Lectura del contador de rendimiento (mismo reloj que `LastPresentTime`).
pub fn qpc_now() -> i64 {
    use windows::Win32::System::Performance::QueryPerformanceCounter;
    let mut now = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
    }
    now
}
