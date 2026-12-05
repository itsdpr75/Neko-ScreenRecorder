// Compositor del cursor del ratón en GPU.
//
// DXGI Desktop Duplication entrega la imagen del escritorio SIN el cursor: la forma
// (`PointerShapeBuffer`) y la posición (`PointerPosition`) llegan aparte, en
// `DXGI_OUTDUPL_FRAME_INFO`. Para que el vídeo muestre el puntero real hay que
// componerlo. Se hace con un shader de píxel sobre la textura de destino (nada de
// píxel a píxel en CPU): se dibuja un quad que cubre solo el rectángulo del cursor y
// se lee del fondo ya copiado. El resto del frame es una copia íntegra del escritorio.
//
// Semántica por tipo de forma (según la documentación de DXGI):
//   - COLOR        : bitmap 32bpp ARGB con alpha normal -> mezcla sobre el fondo.
//   - MONOCHROME   : dos máscaras 1bpp (AND y luego XOR) -> (fondo AND mascara) XOR mascara.
//   - MASKED_COLOR : 32bpp ARGB, alpha 0 = reemplaza el píxel; alpha 0xFF = XOR con el fondo.
//
// `DXGI_OUTDUPL_POINTER_SHAPE_INFO.HotSpot` no se resta: Windows documenta que el
// cursor se dibuja con su esquina superior izquierda en `PointerPosition.Position`
// y que el hotspot NO se usa para colocar la forma.

use anyhow::{anyhow, bail, Result};
use windows::core::{Interface, PCSTR};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RasterizerState,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_WRITE, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_TEXTURE_ADDRESS_CLAMP,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R8_UINT, DXGI_SAMPLE_DESC,
};

/// Valores de `DXGI_OUTDUPL_POINTER_SHAPE_TYPE`.
pub const SHAPE_MONO: u32 = 1;
pub const SHAPE_COLOR: u32 = 2;
pub const SHAPE_MASKED_COLOR: u32 = 4;

/// Forma del puntero tal como la entrega DXGI (sin decodificar).
#[derive(Clone, Debug)]
pub struct CursorShape {
    pub kind: u32,
    /// Ancho real del cursor en píxeles.
    pub width: u32,
    /// Alto real del cursor (en MONOCHROME el buffer trae las dos máscaras apiladas).
    pub height: u32,
    /// Bytes por fila del buffer de DXGI (en MONOCHROME es también la fila de cada máscara).
    pub pitch: u32,
    /// Buffer crudo de DXGI (`PointerShapeBuffer`).
    pub data: Vec<u8>,
}

impl CursorShape {
    /// Forma a partir de lo que devuelve `GetFramePointerShape`.
    pub fn from_dxgi(kind: u32, width: u32, height: u32, pitch: u32, data: Vec<u8>) -> Self {
        let real_height = if kind == SHAPE_MONO { height / 2 } else { height };
        Self {
            kind,
            width,
            height: real_height.max(1),
            pitch,
            data,
        }
    }
}

/// Rectángulo del cursor ya recortado a la pantalla.
#[derive(Clone, Copy, Debug)]
pub struct CursorRect {
    /// Rectángulo de dibujo en píxeles del frame: [izq, arriba, der, abajo].
    pub draw: [i32; 4],
    /// Origen (píxel local del cursor) que corresponde a `draw[0..2]`. Permite que un
    /// cursor pegado al borde se dibuje recortado sin desplazar la forma.
    pub origin: [i32; 2],
}

impl CursorRect {
    /// Recorta el cursor a la pantalla. `None` si queda completamente fuera.
    pub fn clipped(x: i32, y: i32, w: u32, h: u32, screen_w: u32, screen_h: u32) -> Option<Self> {
        let left = x.max(0);
        let top = y.max(0);
        let right = (x + w as i32).min(screen_w as i32);
        let bottom = (y + h as i32).min(screen_h as i32);
        if right <= left || bottom <= top {
            return None;
        }
        Some(Self {
            draw: [left, top, right, bottom],
            origin: [left - x, top - y],
        })
    }
}

const SHADER: &str = r#"
cbuffer CursorCB : register(b0)
{
    float4 g_rect;        // izq, arriba, der, abajo (píxeles del frame)
    float2 g_tex_size;    // tamaño del frame
    float2 g_cursor_size; // tamaño real de la forma del cursor
    float2 g_origin;      // píxel local del cursor en g_rect.xy
    uint   g_kind;        // 1 = mono, 2 = color, 4 = color con máscara
    uint   g_pad;
};

Texture2D<float4> g_screen : register(t0);
Texture2D<uint4>  g_sprite : register(t1);
Texture2D<uint>   g_mono   : register(t2);

SamplerState g_samp : register(s0);

struct VSOut
{
    float4 pos : SV_Position;
};

VSOut VSMain(uint vid : SV_VertexID)
{
    static const float2 corners[6] =
    {
        float2(0, 0), float2(1, 0), float2(0, 1),
        float2(1, 0), float2(1, 1), float2(0, 1)
    };
    float2 p = lerp(g_rect.xy, g_rect.zw, corners[vid]);
    VSOut o;
    o.pos = float4(p.x / g_tex_size.x * 2.0 - 1.0,
                   1.0 - p.y / g_tex_size.y * 2.0,
                   0.0, 1.0);
    return o;
}

float4 PSMain(float4 pos : SV_Position) : SV_Target
{
    float2 local = pos.xy - g_rect.xy + g_origin;
    int2 cp = (int2)floor(local);
    int2 maxp = int2(g_cursor_size) - 1;
    uint2 up = (uint2)clamp(cp, int2(0, 0), maxp);

    float4 bg = g_screen.SampleLevel(g_samp, pos.xy / g_tex_size, 0);

    if (g_kind == 1) // MONOCHROME: (fondo AND mascara) XOR mascara
    {
        uint bit = 0x80u >> (up.x & 7u);
        uint andBits = g_mono.Load(int3(up.x >> 3, up.y, 0));
        uint xorBits = g_mono.Load(int3(up.x >> 3, up.y + (uint)g_cursor_size.y, 0));
        bool keep = (andBits & bit) != 0;
        bool invert = (xorBits & bit) != 0;
        float3 c;
        if (!keep && !invert) c = float3(0.0, 0.0, 0.0);
        else if (!keep && invert) c = float3(1.0, 1.0, 1.0);
        else if (keep && !invert) c = bg.rgb;
        else c = 1.0 - bg.rgb;
        return float4(c, 1.0);
    }

    uint4 sprite = g_sprite.Load(int3(up, 0));

    if (g_kind == 4) // MASKED_COLOR: alpha 0 reemplaza, 0xFF hace XOR
    {
        uint3 dst = (uint3)round(saturate(bg.rgb) * 255.0);
        uint3 res = (sprite.a == 0u) ? sprite.rgb : (dst ^ sprite.rgb);
        return float4((float3)res / 255.0, 1.0);
    }

    float a = sprite.a / 255.0;
    return float4(lerp(bg.rgb, (float3)sprite.rgb / 255.0, a), 1.0);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rect: [f32; 4],
    tex_size: [f32; 2],
    cursor_size: [f32; 2],
    origin: [f32; 2],
    kind: u32,
    pad: u32,
}

/// Estado en GPU del compositor: pipeline + textura de la forma actual.
pub struct CursorComposer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    constants: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    /// Textura de la forma (R8_UINT para mono, R8G8B8A8_UINT para color).
    shape_tex: Option<ID3D11Texture2D>,
    shape_srv: Option<ID3D11ShaderResourceView>,
    kind: u32,
}

impl CursorComposer {
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<Self> {
        unsafe {
            let vs_blob = compile(device, "VSMain", "vs_5_0")?;
            let ps_blob = compile(device, "PSMain", "ps_5_0")?;

            let mut vs = None;
            let mut ps = None;
            device
                .CreateVertexShader(blob_bytes(&vs_blob), None, Some(&mut vs))
                .map_err(|e| anyhow!("No se pudo crear el vertex shader del cursor: {e}"))?;
            device
                .CreatePixelShader(blob_bytes(&ps_blob), None, Some(&mut ps))
                .map_err(|e| anyhow!("No se pudo crear el pixel shader del cursor: {e}"))?;

            let buffer_desc = D3D11_BUFFER_DESC {
                ByteWidth: std::mem::size_of::<Constants>() as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let mut constants = None;
            device
                .CreateBuffer(&buffer_desc, None, Some(&mut constants))
                .map_err(|e| anyhow!("No se pudo crear el constant buffer del cursor: {e}"))?;

            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device
                .CreateSamplerState(&sampler_desc, Some(&mut sampler))
                .map_err(|e| anyhow!("No se pudo crear el sampler del cursor: {e}"))?;

            let raster_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: false.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: true.into(),
                ScissorEnable: true.into(),
                MultisampleEnable: false.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut raster = None;
            device
                .CreateRasterizerState(&raster_desc, Some(&mut raster))
                .map_err(|e| anyhow!("No se pudo crear el rasterizer state del cursor: {e}"))?;

            Ok(Self {
                device: device.clone(),
                context: context.clone(),
                vs: vs.ok_or_else(|| anyhow!("CreateVertexShader no devolvió shader"))?,
                ps: ps.ok_or_else(|| anyhow!("CreatePixelShader no devolvió shader"))?,
                constants: constants
                    .ok_or_else(|| anyhow!("CreateBuffer no devolvió constant buffer"))?,
                sampler: sampler.ok_or_else(|| anyhow!("CreateSamplerState no devolvió sampler"))?,
                raster: raster.ok_or_else(|| anyhow!("CreateRasterizerState no devolvió estado"))?,
                shape_tex: None,
                shape_srv: None,
                kind: 0,
            })
        }
    }

    /// Sube la forma del cursor a una textura (solo cuando DXGI avisa de un cambio).
    ///
    /// En MONOCHROME el buffer son dos máscaras 1bpp apiladas (AND arriba, XOR abajo),
    /// así que se sube tal cual como textura R8_UINT de `pitch` x `2*alto`. En los
    /// modos de color se reordena BGRA -> RGBA para poder usar `Load` con enteros
    /// exactos (sin filtrado ni redondeos en el XOR).
    pub fn upload(&mut self, shape: &CursorShape) -> Result<()> {
        let (format, tex_w, tex_h, row_pitch, pixels) = if shape.kind == SHAPE_MONO {
            let need = (shape.pitch as usize) * (shape.height as usize) * 2;
            if shape.data.len() < need {
                bail!(
                    "Máscara de cursor incompleta ({} < {} bytes)",
                    shape.data.len(),
                    need
                );
            }
            (
                DXGI_FORMAT_R8_UINT,
                shape.pitch,
                shape.height * 2,
                shape.pitch,
                shape.data[..need].to_vec(),
            )
        } else {
            let need = (shape.width as usize) * (shape.height as usize) * 4;
            if shape.data.len() < need {
                bail!(
                    "Forma de cursor incompleta ({} < {} bytes)",
                    shape.data.len(),
                    need
                );
            }
            let mut rgba = Vec::with_capacity(need);
            for px in shape.data[..need].chunks_exact(4) {
                rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
            (
                DXGI_FORMAT_R8G8B8A8_UINT,
                shape.width,
                shape.height,
                shape.width * 4,
                rgba,
            )
        };

        if tex_w == 0 || tex_h == 0 {
            bail!("Forma de cursor vacía ({}x{})", tex_w, tex_h);
        }

        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: tex_w,
                Height: tex_h,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr() as *const std::ffi::c_void,
                SysMemPitch: row_pitch,
                SysMemSlicePitch: 0,
            };
            let mut texture: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut texture))
                .map_err(|e| anyhow!("No se pudo crear la textura del cursor: {e}"))?;
            let texture = texture.ok_or_else(|| anyhow!("CreateTexture2D no devolvió textura"))?;
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            self.device
                .CreateShaderResourceView(&texture, None, Some(&mut srv))
                .map_err(|e| anyhow!("No se pudo crear la vista de la forma del cursor: {e}"))?;
            let srv = srv.ok_or_else(|| anyhow!("CreateShaderResourceView no devolvió vista"))?;

            self.shape_tex = Some(texture);
            self.shape_srv = Some(srv);
            self.kind = shape.kind;
        }
        Ok(())
    }

    /// Dibuja el cursor sobre `target` (que ya contiene la copia del escritorio),
    /// leyendo el fondo de `screen`.
    pub fn compose(
        &self,
        screen: &ID3D11ShaderResourceView,
        target: &ID3D11RenderTargetView,
        rect: CursorRect,
        shape: &CursorShape,
        frame_w: u32,
        frame_h: u32,
    ) -> Result<()> {
        let Some(sprite) = self.shape_srv.as_ref() else {
            return Ok(());
        };
        if self.kind != shape.kind {
            // La forma cambió de tipo y aún no se subió: no se inventa nada.
            return Ok(());
        }

        let c = Constants {
            rect: [
                rect.draw[0] as f32,
                rect.draw[1] as f32,
                rect.draw[2] as f32,
                rect.draw[3] as f32,
            ],
            tex_size: [frame_w as f32, frame_h as f32],
            cursor_size: [shape.width as f32, shape.height as f32],
            origin: [rect.origin[0] as f32, rect.origin[1] as f32],
            kind: shape.kind,
            pad: 0,
        };

        unsafe {
            let cb_resource: windows::Win32::Graphics::Direct3D11::ID3D11Resource =
                self.constants.cast()?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&cb_resource, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| anyhow!("Map del constant buffer falló: {e}"))?;
            std::ptr::copy_nonoverlapping(
                &c as *const Constants as *const u8,
                mapped.pData as *mut u8,
                std::mem::size_of::<Constants>(),
            );
            self.context.Unmap(&cb_resource, 0);

            let viewport = windows::Win32::Graphics::Direct3D11::D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: frame_w as f32,
                Height: frame_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            let scissor = windows::Win32::Foundation::RECT {
                left: rect.draw[0],
                top: rect.draw[1],
                right: rect.draw[2],
                bottom: rect.draw[3],
            };

            self.context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            self.context.RSSetViewports(Some(&[viewport]));
            self.context.RSSetScissorRects(Some(&[scissor]));
            self.context.RSSetState(&self.raster);
            self.context
                .IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.context.VSSetShader(&self.vs, None);
            self.context.PSSetShader(&self.ps, None);
            // El vertex shader calcula la posición del quad con el mismo cbuffer.
            self.context
                .VSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            self.context.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            // La misma vista va en t1 (color) y t2 (máscaras mono): en MONOCHROME
            // el shader lee las máscaras del slot t2.
            self.context.PSSetShaderResources(
                0,
                Some(&[Some(screen.clone()), Some(sprite.clone()), Some(sprite.clone())]),
            );
            self.context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            self.context.Draw(6, 0);

            // Se liberan las vistas: la próxima vuelta reescribe esas texturas con
            // CopyResource y tenerlas enlazadas sería un error de uso del recurso.
            self.context.OMSetRenderTargets(None, None);
            self.context
                .PSSetShaderResources(0, Some(&[None, None, None]));
        }
        Ok(())
    }
}

fn blob_bytes(blob: &windows::Win32::Graphics::Direct3D::ID3DBlob) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(
            blob.GetBufferPointer() as *const u8,
            blob.GetBufferSize(),
        )
    }
}

/// Compila el shader en tiempo de ejecución con d3dcompiler (presente en Windows 10/11).
fn compile(
    _device: &ID3D11Device,
    entry: &str,
    target: &str,
) -> Result<windows::Win32::Graphics::Direct3D::ID3DBlob> {
    let mut entry_c = Vec::with_capacity(entry.len() + 1);
    entry_c.extend_from_slice(entry.as_bytes());
    entry_c.push(0);
    let mut target_c = Vec::with_capacity(target.len() + 1);
    target_c.extend_from_slice(target.as_bytes());
    target_c.push(0);

    let mut code: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
    let mut errors: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
    unsafe {
        D3DCompile(
            SHADER.as_ptr() as *const std::ffi::c_void,
            SHADER.len(),
            None,
            None,
            None,
            PCSTR(entry_c.as_ptr()),
            PCSTR(target_c.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
        .map_err(|e| {
            let detail = errors
                .as_ref()
                .map(|b| {
                    String::from_utf8_lossy(blob_bytes(b))
                        .trim()
                        .to_string()
                })
                .unwrap_or_default();
            anyhow!("D3DCompile falló ({entry}): {e} {detail}")
        })?;
    }
    code.ok_or_else(|| anyhow!("D3DCompile no devolvió bytecode para {entry}"))
}
