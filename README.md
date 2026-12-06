# Neko ScreenRecorder

Grabador de pantalla ligero para Windows 10/11, pensado para **sesiones de diseño 3D**
(Unreal Engine, Maya, Blender, Sculptforge…). No es una app de streaming: solo hace
grabación local de alta calidad, con parada instantánea, para luego acelerar el vídeo
en el editor y montar *timelapses* de modelado.

- **Captura:** DXGI Desktop Duplication (la ruta de menor sobrecarga en Windows).
- **Codificación:** por GPU con **NVIDIA NVENC, AMD AMF o Intel Quick Sync** (AV1 / HEVC / H.264) vía FFmpeg, con **caída automática a CPU** (`libx264` / `libx265` / `libsvtav1`) si la máquina no tiene encoder compatible.
- **Contenedor por defecto:** MKV (tolerante a cortes: un cierre forzado no destruye la grabación).
- **UI:** Slint, tema oscuro, ventana compacta (440 px) que crece a 862 px al abrir los ajustes.
- **Cursor:** el puntero del ratón se compone sobre el vídeo (GPU), opcional y configurable.
- **Parada:** cerrar el pipe y el archivo. Sin post-proceso. Medido: **~0,15 s**.

---

## 1. Requisitos

| Componente | Versión usada en el desarrollo |
|---|---|
| Windows | 10 1803 o superior (por el waitable timer de alta resolución) |
| Rust | 1.96.0 (edition 2021) |
| FFmpeg | build *full* con NVENC/AMF/QSV (probado con gyan.dev *full build* 2025-05-07). Puede ir junto al `.exe`; ver §2 |
| GPU | Cualquier GPU con encoder de hardware: NVIDIA (NVENC), AMD (AMF) o Intel (Quick Sync, incluida iGPU). Probado en **RTX 5070 Ti** (driver 610.88). AV1 NVENC requiere RTX 40/50; AMF AV1, RDNA 3; QSV AV1, Arc. |
| CPU | Sin GPU compatible se graba con CPU. Probado: `libx264`/`libx265`/`libsvtav1` a 1080p60 (~150 fps con `ultrafast`/preset 12 en un Ryzen 9). |

Comprobaciones rápidas:

```bash
cargo --version && rustc --version
ffmpeg -version
ffmpeg -h encoder=av1_nvenc    # NVIDIA: debe listar el encoder
ffmpeg -h encoder=h264_amf     # AMD
ffmpeg -h encoder=h264_qsv     # Intel
ffmpeg -encoders | findstr "_nvenc _amf _qsv"
```

La app no se fía de esa lista del build (todos los FFmpeg *full* traen los tres
encoders aunque no haya GPU): la primera vez codifica 3 frames de prueba con cada
candidato y usa el primero que funcione de verdad. En el selector de códec se ve el
encoder elegido (`AV1 (av1_amf)`, `H.264 (h264_nvenc)`, `AV1 (libsvtav1)`…), y la
prioridad es NVENC → AMF → QSV → CPU.

### Dónde busca FFmpeg

La app resuelve los binarios en este orden:

1. **Junto al ejecutable:** `ffmpeg.exe` y `ffprobe.exe` al lado de
   `neko-screen-recorder.exe` (o en un subdirectorio `bin\`). Es lo que usan el
   instalador y la carpeta portable: no hace falta instalar nada ni tocar el `PATH`.
2. **En el `PATH`:** si no hay copia local, se ejecutan `ffmpeg`/`ffprobe` del sistema.

Para usar el del sistema (instalación clásica):

```powershell
winget install --id Gyan.FFmpeg
# o descargar el build "full" de https://www.gyan.dev/ffmpeg/builds/
# y añadir la carpeta bin\ al PATH del usuario
```

Al arrancar, la interfaz avisa si el build en uso no trae NVENC. La ruta concreta que
se está usando se ve en `--print-cmd` y en el log de la grabación.

---

## 2. Compilar

```bash
cd NekoScreenRecorder
cargo build --release
# binario: target\release\neko-screen-recorder.exe
```

Compilación limpia medida en este equipo: **3 min 29 s** (`cargo build --release`),
sin errores ni warnings.

### FFmpeg junto al ejecutable (build.rs)

`build.rs`, además de compilar los `.slint`, copia `ffmpeg.exe` y `ffprobe.exe` a
`target\release\` (o `target\debug\`) para que la salida ya sea portable. Los busca,
por este orden, en:

1. `NEKO_FFMPEG_DIR` (variable de entorno con la carpeta que los contiene).
2. Las carpetas del `PATH`.
3. Rutas típicas: `C:\Program Files\ffmpeg\bin`, `C:\Program Files (x86)\ffmpeg\bin`, `C:\ffmpeg\bin`.

Si no los encuentra, la compilación sigue con un `cargo:warning` y la app usa los del
`PATH`. La copia se salta cuando el destino ya pesa lo mismo (300 MB no se copian en
cada build) y el script solo se reejecuta cuando cambia él mismo o la interfaz; si
borras los binarios a mano, toca `build.rs` para que vuelvan.

Con eso, `target\release\` es una **carpeta portable completa**: se puede copiar a un
USB o a otro equipo con Windows 10/11 y funciona sin instalar FFmpeg (la codificación
se adapta a la GPU que haya, o a la CPU).

### Paquete e instalador

```powershell
setup\Crear-Setup.cmd                 # dist\NekoScreenRecorder-1.4.0-Setup.exe (instalador)
setup\Crear-Setup.cmd -Build          # además compila con cargo
setup\Crear-Paquete.cmd               # solo dist\NekoScreenRecorder (portable, sin instalador)
setup\Crear-Paquete.cmd -Build -Zip   # portable + ZIP
```

El **Setup.exe** lo genera [Inno Setup](https://jrsoftware.org/isinfo.php) 6.6 o superior
(las versiones anteriores no tienen tema oscuro). Si no está instalado:

```powershell
winget install --id JRSoftware.InnoSetup --source winget
```

`setup\neko-setup.iss` describe el instalador:

- **Asistente en tema oscuro** (`WizardStyle=modern dark`) con el emblema del gato como
  icono y las imágenes de `setup\assets\` (`wizard-dark.png` 164x314, `wizard-small.png`
  55x55 y `neko.ico` multi-tamaño; se regeneran con `setup\assets\make-assets.ps1`).
- **Licencia AGPL-3.0** en su propia página del asistente (lee `LICENSE`).
- Instalación **por usuario** en `%LOCALAPPDATA%\Programs\NekoScreenRecorder`, sin
  administrador, con `ffmpeg.exe` y `ffprobe.exe` al lado del ejecutable. Si ya hay
  FFmpeg en el `PATH`, el asistente pregunta si copiar la copia incluida o usar la del
  sistema (en modo silencioso, si existe en el `PATH`, no la copia).
- Acceso directo en el menú Inicio, acceso opcional en el escritorio, entrada en
  *Agregar o quitar programas*, desinstalador propio (cierra la app antes de borrar) y
  opción de lanzar la app al terminar.

Instalación desatendida (para pruebas o despliegue):

```powershell
dist\NekoScreenRecorder-1.4.0-Setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART
```

También queda el instalador en PowerShell (`setup\Instalar.cmd`), útil sin Inno Setup
instalado: hace lo mismo sin interfaz, copiando los archivos a mano.

El instalador (`setup\Instalar.ps1`, copiado como `Instalar.cmd`/`Instalar.ps1` en el
paquete) es por usuario y **no pide administrador**:

- Copia el ejecutable, `ffmpeg.exe` y `ffprobe.exe` a
  `%LOCALAPPDATA%\Programs\NekoScreenRecorder` (carpeta configurable con `-InstallDir`).
  Si encuentra FFmpeg en el `PATH`, pregunta si instalar igualmente la copia incluida;
  con `-NoFfmpeg` no pregunta y usa siempre el del sistema.
- Crea el acceso directo **Neko Screen Recorder** en el menú Inicio.
- Registra la entrada de *Agregar o quitar programas* en `HKCU` y deja allí el
  desinstalador, que borra accesos, registro y carpeta.

### Dependencias (versiones exactas resueltas en `Cargo.lock`)

| Crate | Versión | Uso |
|---|---|---|
| `slint` | 1.19.1 | UI declarativa (backend winit, renderer femtovg) |
| `slint-build` | 1.19.1 | Compilación de `ui/main.slint` (arrastra el resto de archivos `.slint`) |
| `windows` | 0.101.0 | DXGI, D3D11, DWM, Shell, registro, teclas, waitable timer |
| `serde` | 1.0.229 | Configuración |
| `serde_json` | 1.0.145 | Metadatos de `ffprobe` y caché de la biblioteca |
| `toml` | 0.9.12 | Lectura/escritura de `config.toml` |
| `chrono` | 0.4.45 | Marca de tiempo del nombre de archivo |
| `anyhow` | 1.0.105 | Manejo de errores |

---

## 3. Uso

```bash
neko-screen-recorder.exe                # interfaz
neko-screen-recorder.exe --selftest 10  # grabación de prueba sin UI + verificación con ffprobe
neko-screen-recorder.exe --print-cmd    # imprime el comando FFmpeg generado
```

- **Grabar / Detener** y **Pausar / Reanudar** (botones grandes con iconos vectoriales).
- Atajos globales por defecto: **F9** grabar/detener, **F10** pausa (configurables).
  Funcionan con el juego/editor en primer plano.
- Durante la grabación se muestran **tiempo, fps reales y tamaño** del archivo.
- **Pausar** no congela el vídeo: no se graban esos segundos (el tiempo grabado deja de avanzar).
- **Grabaciones** abre la biblioteca de la carpeta de salida (miniaturas, metadatos,
  reproducir, abrir carpeta y convertir a otro códec).

### Fuente de captura

En **Ajustes → Fuente de captura** hay tres modos:

| Modo | Qué graba |
|---|---|
| Pantalla completa | El monitor entero (comportamiento de siempre). |
| Región de pantalla | Un rectángulo fijo. Al pulsar **Elegir región** se abre un overlay a pantalla completa con una foto congelada del escritorio: se arrastra para marcar el área (se ve el tamaño en px) y al soltar queda elegida. **Enter** acepta, **Esc** cancela. **Redefinir región** la cambia en cualquier momento. |
| Ventana específica | Sigue el rectángulo real de la ventana elegida (bordes DWM, sin el marco invisible): si se mueve, la grabación la sigue; si se redimensiona, se reencuadra con bandas negras dentro del lienzo inicial. Si se minimiza, la grabación se **pausa sola** y se reanuda al restaurarla; si se cierra, se **detiene** con aviso, sin romper el archivo. |

La región y la ventana se recortan **en la GPU** (`CopySubresourceRegion`) al tamaño exacto
que se codifica, y los `dirty rects` de DXGI descartan los frames que no tocan la zona:
grabar una ventana de 500x300 cuesta una fracción de grabar 4K.

El overlay es una ventana **sin marco**, del tamaño justo del monitor (no se usa pantalla
completa del gestor de ventanas: el contenido se quedaba en su tamaño declarado y
aparecían franjas negras a la derecha y abajo), colocada en (0,0) y forzada al frente por
Win32. El teclado (Enter/Esc) lo atiende la propia ventana del overlay y, mientras está
abierto, el refresco periódico de 200 ms no toca **nada** de la ventana principal: cada
tick que actualizaba sus propiedades hacía que el arrastre perdiera la captura del ratón
a mitad de la selección (la selección se quedaba clavada y parecía ir a tirones).

### Biblioteca y conversión

El panel **Grabaciones** ensancha la ventana hasta ~1020 px y lista los vídeos de la
carpeta de salida (solo esa carpeta) con scroll vertical. Cada tarjeta muestra miniatura
(capturada con FFmpeg y cacheada en `%APPDATA%\NekoScreenRecorder\thumbs`), nombre,
duración, fps, resolución, bitrate, códec, contenedor y tamaño; los metadatos salen de
`ffprobe -print_format json` y se cachean por ruta + fecha + tamaño.

- **Reproducir**: abre el vídeo con el reproductor predeterminado (también al pulsar la
  miniatura).
- **Carpeta**: abre el Explorador con el archivo seleccionado.
- **Convertir**: abre el panel de conversión como **tercera columna** (la ventana pasa a
  ~1392 px) con las opciones del archivo elegido:

  - **Contenedor** y **códec** por separado (MP4 + H.264 por defecto). Solo se ofrecen
    combinaciones que FFmpeg admite: al cambiar el códec la lista de contenedores se
    recalcula (H.264/H.265 → MP4 o MKV; AV1 → MP4, MKV o WebM; VP9 → WebM o MKV).
  - **Preset**: *Lento (mejor calidad)* o *Rápido* (x264/x265 `slow`/`veryfast`,
    NVENC `p7`/`p5`, SVT-AV1 `4`/`8`, VP9 `cpu-used 2`/`5`).
  - **Usar GPU**: usa el mejor encoder de la tarjeta (`h264_nvenc`/`_amf`/`_qsv`, etc.)
    cuando el códec tiene encoder compatible; si no hay ninguno, la conversión cae a
    CPU sola. VP9 no tiene encoder de GPU en la app: la casilla se deshabilita y se hace
    con `libvpx-vp9`.
  - **Avanzado** (desplegable): resolución y fps de salida (en la misma fila), slider de
    **bitrate de vídeo** y, debajo, códec de audio (copiar / AAC / Opus / MP3 / sin audio)
    y slider de **bitrate de audio**.

  La conversión corre en un proceso FFmpeg aparte (no bloquea la UI ni interrumpe una
  grabación). El panel muestra barra, **porcentaje** y la **velocidad** que reporta
  FFmpeg (`x1.85`), y la tarjeta de la lista repite `% · velocidad · destino`. Se puede
  **cancelar** en cualquier momento (se mata FFmpeg y se borra el archivo a medias). El
  resultado queda como `<nombre>_conv.<ext>` en la misma carpeta y la lista se refresca
  sola al terminar.

### Configuración

Se guarda en `%APPDATA%\NekoScreenRecorder\config.toml` y se edita también desde
**Ajustes** (el icono de la cabecera o el botón inferior): la ventana se ensancha y el
panel aparece a la derecha, sin scroll vertical. Valores por defecto:

| Ajuste | Valor por defecto | Opciones |
|---|---|---|
| FPS | 60 | 120, 90, 75, 60, 50, 45, 30, 25, 24, 20, 15, 12, 8 + personalizado |
| Resolución | 1920x1080 | 3840x2160, 2560x1440, 1920x1080, 1600x900, 1280x720 + personalizada |
| Bitrate | 40 Mbps | 15 / 25 / 40 / 80 Mbps + personalizado, o modo CQ |
| Códec | AV1 (mejor encoder disponible) | H.264, HEVC |
| Contenedor | MKV | MP4, WebM |
| Preset | Calidad (p7 / `quality` / `slow` / `veryfast`) | Rápido (p6 / `speed` / `veryfast` / `ultrafast`) |
| Audio | desactivado | escritorio (Stereo Mix) y/o micrófono |
| Puntero del ratón | sí (`record_cursor = true`) | sí / no |
| Fuente | pantalla completa (`capture_source = "full"`) | `region` / `window` |
| Región | sin definir (`region = [x, y, ancho, alto]`) | se elige con el overlay |
| Ventana | sin definir (`window_handle` + `window_title`) | se elige en el desplegable |
| Carpeta | `%USERPROFILE%\Videos\NekoScreenRecorder` | libre |
| Archivo | `neko_AAAA-MM-DD_HH-mm-ss.ext` | — |
| Monitor | 0 (principal) | índice en `monitor` del TOML |
| Color de acento | color del sistema (DWM) | casilla en Ajustes o `accent_color` en el TOML |

La resolución es la **de salida**: si el monitor no coincide, FFmpeg escala
manteniendo proporción y añade bandas negras.

---

## 4. Arquitectura

```
main.rs ──► ui/mod.rs (Slint, hilo de interfaz)
             │  timers cada 200 ms: tiempo, fps, tamaño, atajos pendientes
             ▼
         encoder/mod.rs  ── hilo "neko-capture"
             │   1. Capturer::new()                 → tamaño real del monitor
             │   2. probe_audio()                   → validación de dispositivos
             │   3. spawn ffmpeg (rawvideo por stdin)
             │   4. bucle por frame nuevo: drenar DXGI → staging (ping-pong) → BGRA
             │        └─ canal acotado (2) ──► hilo escritor ──► stdin de ffmpeg
             └─ stop: cerrar canal → EOF → FFmpeg escribe el cierre del MKV
capture/mod.rs  ── DXGI Desktop Duplication + recorte (región/ventana) + puntero
capture/cursor.rs ── composición del cursor en GPU (shader D3D11)
window.rs       ── EnumWindows, rect DWM de la ventana seguida, estados
library/mod.rs  ── escaneo de la carpeta, ffprobe JSON, miniaturas en caché
encoder/hw.rs   ── detección NVENC/AMF/QSV/CPU y flags de cada familia
convert/mod.rs  ── conversiones FFmpeg con progreso y cancelación
config/mod.rs   ── TOML, presets, color de acento del registro
hotkeys.rs      ── GetAsyncKeyState (F1-F24, A-Z, 0-9)
```

La interfaz está troceada en archivos para poder iterar sin navegar un archivo de mil
líneas (`slint-build` compila `ui/main.slint` y este importa el resto):

```
ui/main.slint            ventana, cabecera, anchura según panel y overlay de región
ui/main-controls.slint   controles y estadísticas del panel izquierdo
ui/settings-panel.slint  panel de ajustes completo
ui/recordings-panel.slint lista con scroll de la biblioteca
ui/cards.slint           tarjeta de una grabación
ui/common.slint          tokens de color, iconos vectoriales y botones
```

Puntos de diseño relevantes:

- **Nada bloquea la UI.** Captura, encode y cierre del archivo viven fuera del hilo de
  interfaz; hasta la parada se hace en un hilo aparte y la UI recoge el resultado.
- **Backpressure controlado.** El canal entre captura y escritor tiene capacidad 2. Si
  NVENC se atrasa, el fotograma se descarta y se cuenta (`dropped`) en lugar de
  congelar el sistema.
- **Solo se codifican frames nuevos reales.** DXGI entrega la imagen compuesta cuando el
  escritorio cambia de verdad. Cada `AcquireNextFrame` se drena hasta el timeout 0 y se
  conserva únicamente la imagen más reciente; las anteriores se tiran sin copiarlas
  (`superseded`). No se reenvía el último frame a ritmo fijo, así que no aparecen frames
  viejos mezclados con los nuevos al mover ventanas.
- **Pacing de salida con waitable timer de alta resolución.** `thread::sleep` en Windows
  tiene granularidad de ~15,6 ms; se usa `CreateWaitableTimerExW` con
  `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` (error < 0,5 ms). El timer solo retrasa la
  emisión cuando `cfg.fps` es menor que el refresco de pantalla: nunca fabrica frames.
- **Timestamps reales (VFR).** Cada frame lleva su `LastPresentTime` de DXGI (reloj QPC);
  se usa para el reloj de la grabación y para descartar entregas repetidas o fuera de
  orden. FFmpeg recibe los tiempos con `-use_wallclock_as_timestamps 1` y
  `-fps_mode passthrough`, de modo que el muxer interpola con tiempos reales en vez de
  asumir CFR a ciegas (antes un hueco de 0,7 s se convertía en 0,7 s de frames falsos).
- **Staging en ping-pong.** Dos staging textures alternas + `Flush` tras `CopyResource`:
  mientras la CPU lee una, la siguiente copia de GPU va a la otra, así la lectura nunca
  se serializa con la copia recién lanzada.
- **Cursor del ratón (opcional).** DXGI no incluye el puntero en la textura: llega en
  `DXGI_OUTDUPL_FRAME_INFO` (`PointerPosition` + `PointerShapeBuffer`). Con
  `record_cursor = true` se guarda la forma cuando cambia y se compone en GPU antes de
  enviar cada frame: `CopyResource` del escritorio a una textura de trabajo y un pase de
  píxel que dibuja solo el rectángulo del cursor (COLOR con alpha, MONOCHROME con
  `(fondo AND mascara) XOR mascara`, MASKED_COLOR con reemplazo/XOR según el alpha). La
  forma se sube a una textura una sola vez por cambio; la posición se usa como esquina
  superior izquierda (Windows documenta que el hotspot no se resta). Con el ajuste en
  "no" no se crea ni el shader ni las texturas: ruta directa, coste cero.
- **Entregas "solo de puntero".** Los frames con `LastPresentTime = 0` no traen imagen
  nueva. Ahora NO se ignoran del todo: actualizan posición y forma del cursor, pero no
  generan vídeo (si lo hicieran, se grabaría pantalla en negro o duplicados).
- **Reconexión automática.** `DXGI_ERROR_ACCESS_LOST` (cambio de resolución, UAC, HDR)
  reconstruye la duplicación sin cerrar el archivo.
- **Recorte en GPU, no en CPU.** La duplicación siempre entrega el monitor completo, pero
  solo se copia a staging el rectángulo elegido (`CopySubresourceRegion` con `D3D11_BOX`)
  hacia texturas del tamaño de salida. El tamaño de salida se fija al empezar y nunca
  cambia a mitad de archivo: si la ventana seguida se redimensiona, se copia en el mismo
  lienzo y el resto se rellena de negro (letterbox), así el encoder no se reconfigura.
- **Dirty rects.** Si DXGI informa de los rectángulos sucios (`GetFrameDirtyRects`) y
  ninguno toca la región/ventana grabada, el frame se salta sin copiarlo (`skipped`).
  Con pantalla completa se copia siempre.
- **El cursor se desplaza al espacio de la región.** `PointerPosition` viene en coordenadas
  del monitor; se resta el origen del recorte y se descarta si cae fuera, de modo que en un
  vídeo de región el puntero no aparece cuando está fuera de la zona.
- **Biblioteca en segundo plano.** `ffprobe` y las miniaturas corren en el hilo
  `neko-scan`; la UI solo recibe rutas y texto (las imágenes se cargan en el hilo de
  interfaz porque `slint::Image` no es `Send`).
- **Conversión independiente.** Cada trabajo es un proceso FFmpeg con `-progress pipe:1`;
  el porcentaje se calcula contra la duración real de `ffprobe` y el botón Cancelar mata
  el proceso y borra el archivo parcial.
- **NVENC no usa SM.** El encoder corre en el chip dedicado; el juego/editor conserva
  sus fps. La captura DXGI lee la textura compuesta por el compositor (no inyecta hooks).

---

## 5. Comandos FFmpeg generados

Sondeo de 10 s de escritorio real con la configuración por defecto (AV1 + MKV + 1080p):

### 1080p60

```
ffmpeg -hide_banner -loglevel warning -nostats -y -use_wallclock_as_timestamps 1 -f rawvideo -pix_fmt bgra -s 1920x1080 -framerate 60 -i pipe:0 -map 0:v:0 -fps_mode passthrough -vf format=nv12 -pix_fmt nv12 -c:v av1_nvenc -preset p7 -tune hq -rc vbr -b:v 40M -maxrate 40M -bufsize 80M -g 120 -rc-lookahead 0 -colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv -f matroska salida.mkv
```

### 1080p20

```
ffmpeg -hide_banner -loglevel warning -nostats -y -use_wallclock_as_timestamps 1 -f rawvideo -pix_fmt bgra -s 1920x1080 -framerate 20 -i pipe:0 -map 0:v:0 -fps_mode passthrough -vf format=nv12 -pix_fmt nv12 -c:v av1_nvenc -preset p7 -tune hq -rc vbr -b:v 40M -maxrate 40M -bufsize 80M -g 40 -rc-lookahead 0 -colorspace bt709 -color_primaries bt709 -color_trc bt709 -color_range tv -f matroska salida.mkv
```

Notas de los flags:

- `-pix_fmt bgra` en la entrada = lo que entrega DXGI sin convertir en Rust.
- `-use_wallclock_as_timestamps 1` + `-fps_mode passthrough` = el pipe no lleva
  timestamps; FFmpeg sella cada frame al leerlo (el escritor lo entrega en cuanto se
  captura) y conserva ese espaciado irregular tal cual, sin duplicar ni tirar frames.
- `-framerate` sigue fijando la base temporal de la entrada y el hint de fps de NVENC
  para el rate control; subirlo (p. ej. a 1000) haría que NVENC repartiera el bitrate
  entre 16 veces más frames (medido: 156 KB en vez de 1,25 MB para el mismo clip).
- `-vf format=nv12` + `-pix_fmt nv12` = formato que consume NVENC (conversión en
  swscale, vectorizada; el encoder sigue en GPU).
- `-g fps*2` = GOP de 2 s: más eficiente y cómodo al acelerar en el editor.
- Con GPU AMD o Intel cambian los flags: AMF usa `-quality quality|speed -rc vbr_peak`
  (o `-rc cqp -qp_i/-qp_p/-qp_b` en modo CQ) y QSV `-preset veryfast|slow`
  (`-global_quality` en modo CQ). En CPU: `-preset ultrafast|veryfast` + `-crf`/`-b:v`
  (`libsvtav1` con `-preset 12|9`).
- Modo CQ NVENC: sustituye `-rc vbr -b:v …` por `-rc constqp -qp <valor>`.
- Con audio: se añaden `-f dshow -i audio="…"`, `-map 1:a:0` y `-c:a aac -b:a 192k`
  (`libopus` si el contenedor es WebM).

---

## 6. Resultados de las pruebas

Equipo: RTX 5070 Ti, monitor 1920x1080, **Windows 10 Pro 22H2 (build 19045)**. Todas las
pruebas de este documento están hechas en Windows 10; en Windows 11 las APIs usadas son
las mismas (ver §1), pero no se han ejecutado allí.

| Prueba | Resultado |
|---|---|
| Compilación limpia (`cargo build --release`) | 3 min 29 s, 0 errores, 0 warnings |
| Arranque de la interfaz | ventana "Neko ScreenRecorder", respondiendo, ~135 MB RAM |
| Grabación de 10 s moviendo una ventana rápido (AV1/MKV/1080p60/40 Mbps) | **562 frames codificados** de **588 entregados por DXGI**; 13 descartados; 6,78 MB; `duration=9.72 s` |
| FPS reales | 57,8 fps (paso medio de PTS 17,3 ms) |
| **Tiempo de parada** | **0,133 s** (medido con reloj monotónico) |
| Verificación `ffprobe` | `codec_name=av1`, `1920x1080`, `r_frame_rate=60/1`, `time_base=1/1000`, `matroska` |
| Duplicados consecutivos | `mpdecimate`: 563 frames decodificados → **561 retenidos** (2 duplicados, 0,35 %) |
| Contenido | fotogramas extraídos en t=1/5/8 s: escritorio real y la ventana movida en posiciones distintas |
| Cursor activado, 6 s moviendo el ratón en círculos (+ ventana meciéndose) | **658 entregados**, **295 codificados**, 10 descartados, **295 frames con cursor**; 8,73 MB; `duration=5,68 s` |
| Cursor desactivado, 5 s en las mismas condiciones | **541 entregados**, **253 codificados**, 9 descartados, **0 frames con cursor**; 7,19 MB |
| Comprobación visual del puntero | fotogramas extraídos con el cursor en posiciones distintas, forma real (flecha blanca/negra y flecha color) y **sin estelas** de posiciones anteriores |
| Panel de ajustes | ventana 440 → 862 px al abrir, panel lateral completo (fuente, FPS, resolución, bitrate, preset, códec, contenedor, CQ, carpeta, cursor, audio, acento) sin scroll vertical; vuelve a 440 px al cerrar |
| **Región** (882x592) 12 s moviendo la ventana dentro y fuera + cursor entrando y saliendo | cut = 180, 7 descartados, restos fuera de la zona saltados; `ffprobe`: **882x592**, `duration=11,38 s` |
| **Región: alineación** | el frame del vídeo y una captura directa del mismo rectángulo dan, en una búsqueda de desplazamiento ±2 px, **óptimo (0,0)** con diferencia media 1,35/255 (solo compresión): sin offset de 1-2 px |
| **Región: cursor** | compuesto dentro de la región en la posición exacta (800,500 → 393,200 en el frame) y **ausente** cuando el puntero sale de la zona |
| **Región desde la UI** | arrastre en el overlay → `region = [600, 400, 500, 300]` en `config.toml`; el botón pasa a "Redefinir región" y la grabación sale a **500x300** |
| **Ventana** | `width=882 height=592` al empezar; al mover la ventana el vídeo la sigue (título en la fila 0 del frame); al encogerla a 420x320 el resto del lienzo queda negro (letterbox) |
| **Ventana minimizada** | la grabación se pausa sola: el estado de la app muestra "La ventana se minimizó: grabación en pausa" y al restaurarla vuelve a `recording` |
| **Ventana cerrada** | el hilo de captura termina, FFmpeg cierra el archivo (MKV válido) y la parada mide 0,000 s: sin cuelgues |
| **Biblioteca** | 13 vídeos: miniaturas (PNG 320 px en caché), nombre, 1920x1080, 60 fps, AV1, MKV, 00:53, 161,7 MB, 24,1 Mbps; panel 440 → 1020 px |
| **Conversión MP4 H.264** | 53,6 s de 1080p60 AV1 (161,7 MB) → MP4 H.264 en **~27 s** (52 MB, `duration=53,616`); un clip de 14 s tarda **0,7 s** y uno de 5 s **0,1 s** |
| **Cancelar conversión** | a los pocos segundos del 11 %: el proceso FFmpeg desaparece y el `_conv.mp4` parcial se borra |
| **Regresión pantalla completa** | `1920x1080`; con cursor 43/43 frames compuestos, sin cursor **0** |

Los MKV quedan en `%USERPROFILE%\Videos\NekoScreenRecorder`.

---

## 7. Limitaciones conocidas

1. **No es *zero-copy* estricto.** DXGI entrega la imagen en una textura GPU; el hilo de
   captura la copia a una *staging texture* y la baja a RAM para inyectarla por stdin a
   FFmpeg (una lectura GPU→CPU por frame + conversión BGRA→NV12 en swscale). Medido:
   sobra ancho de banda a 1080p60 (600 frames procesados en ~4,5 s de prueba sintética),
   pero a 4K60 el pipe de ~2 GB/s es el límite práctico. Para zero-copy real habría que
   usar `ffmpeg` con `ddagrab` (duplicación dentro de FFmpeg) o un encoder in-process con
   texturas D3D11 compartidas; se descartó por robustez y por el control de pausa/backpressure.
2. **Un solo monitor** (índice en el TOML, sin selector en la UI). Región y ventana se
   recortan del monitor indicado en `monitor`, pero el overlay de selección y la región
   guardada viven en el espacio del monitor **principal**: para grabar en otro monitor
   hay que definir la región teniéndolo en cuenta (no hay overlay por monitor).
3. **Sin vista previa** (a propósito: la previa añade copias y consume GPU).
4. **HDR / 10 bits no soportado:** si el escritorio entrega otro formato, se muestra un
   error claro y no se graba (desactivar HDR).
5. **Audio experimental (DirectShow):** necesita "Stereo Mix"/"Mezcla estéreo" habilitado
   y no captura audio por aplicación. Si el dispositivo no existe, se graba sin sonido y
   se avisa en el estado; no se cae.
6. **MP4 sin `faststart`** (el remux añadiría post-proceso y rompería la parada
   instantánea). Si la app se cierra a lo bruto, MKV sobrevive mejor: es el contenedor recomendado.
7. **WebM no admite H.264**; la combinación se rechaza con mensaje.
8. **Atajos de una sola tecla** (F1-F24, A-Z, 0-9), sin combinaciones con Ctrl/Alt/Shift.
9. **Pantalla estática = sin frames.** Al no duplicar el último frame, un tramo sin
   cambios no genera imagen nueva: si la grabación termina en estático, ese último tramo
   no suma duración (los huecos intermedios sí, porque el siguiente frame real los cubre).
   Los frames perdidos por *backpressure* o por coalescer DXGI se cuentan en `dropped`.
10. **La pausa deja un hueco congelado.** Con timestamps de pared, los segundos en pausa
    aparecen como imagen congelada en vez de recortarse del vídeo (el reloj de la UI sí se
    detiene). Para recortarlos haría falta escribir los PTS propios (muxer intermedio).
11. Cambio de resolución/desconexión de pantalla durante la grabación: se detiene la
    grabación para no corromper el archivo (el MKV queda reproducible).
12. Solo Windows, sin *system tray* ni autoarranque.
13. **Mover el ratón no genera frames.** Con el escritorio quieto, DXGI solo entrega
    avisos de puntero (sin imagen nueva) y el vídeo no avanza: el cursor aparece en los
    frames que sí se graban, pero un tramo de ratón sobre pantalla estática no crea vídeo.
14. **El cursor va con retraso de un frame.** Se dibuja con la posición conocida al
    capturar la imagen; si el ratón se mueve entre adquisiciones, el puntero de ese frame
    queda donde estaba al inicio (imperceptible a 60 fps, visible en movimientos muy bruscos).
15. El cursor solo se compone en pantallas SDR de un monitor; con HDR el formato no es
    BGRA y la grabación se rechaza antes de llegar al cursor.
16. **Grabar una ventana no la aísla.** Se recorta el escritorio compuesto, así que si otra
    ventana tapa la elegida, en el vídeo se ve la que está encima (no se usa `PrintWindow`
    ni miniaturas DWM). Tampoco se graba mientras está minimizada: se pausa.
17. **La ventana crece → se recorta.** El lienzo se fija al tamaño inicial de la ventana;
    si después es más grande, solo entra la parte superior izquierda. Si es más pequeña,
    el resto se rellena de negro (letterbox). Es el precio de no reconfigurar NVENC a mitad
    de archivo.
18. **La biblioteca solo mira la carpeta de salida.** La primera pasada con muchos vídeos
    tarda unos ms por archivo (y ~100 ms por miniatura nueva), pero corre en segundo plano.
    Las miniaturas y metadatos se cachean por ruta + fecha + tamaño: si un archivo cambia,
    se regeneran.
19. **Conversión:** VP9 es siempre software (`libvpx-vp9`) y por eso la casilla de GPU
    se deshabilita con ese códec; H.264/H.265/AV1 usan el encoder de la GPU (NVENC, AMF
    o QSV) si la casilla está marcada, y `libx264`/`libx265`/`libsvtav1` si no hay GPU
    compatible o la casilla está desmarcada. Se permite una
    conversión por archivo; se puede convertir mientras se graba. Si el contenedor no
    admite el audio original (AAC en WebM) se recodifica solo, y el panel lo avisa.
    No hay preset de GIF.
20. **El panel de grabaciones vuelve arriba** al refrescarse la lista: durante una
    conversión el modelo se reconstruye con cada avance de progreso, lo que reinicia el
    scroll. Al terminar, la lista se recarga y el archivo convertido aparece primero.
21. El selector de ventanas oculta las ventanas de herramientas, las ocultas y las que
    miden menos de 80x80; si la ventana elegida se cierra, la app lo detecta al grabar (o
    al terminar la grabación) y lo avisa en vez de fallar.
22. **FFmpeg empaquetado y licencia.** El build "full" de gyan.dev se compila con
    `--enable-gpl`, así que `ffmpeg.exe`/`ffprobe.exe` viajan bajo **GPL v3** (la app es
    AGPL-3.0, ver §8): al redistribuir el paquete hay que mantener `FFmpeg-LICENCIA.txt`
    (lo genera `Crear-Paquete.ps1`) y ofrecer el código fuente de FFmpeg. La app no
    modifica FFmpeg, solo lo ejecuta como proceso aparte. Los binarios ocupan ~300 MB,
    de ahí el tamaño de la carpeta portable.

---

## 8. Licencia

**Neko ScreenRecorder se distribuye bajo la GNU Affero General Public License v3.0**
(el texto completo está en `LICENSE`; `Cargo.toml` declara `AGPL-3.0-or-later`).

En la práctica, para este proyecto (una app de escritorio) la AGPL funciona como la GPL
v3 para quien la usa o la modifica, y además exige ofrecer el código fuente a los
usuarios que interactúan con ella **por red** si algún día se le añade un servidor.

Los binarios de FFmpeg que viajan junto al ejecutable **no** son parte del programa:
son un build independiente de gyan.dev bajo **GPL v3**, que la app se limita a ejecutar
como proceso aparte. Su licencia y su código fuente están en `FFmpeg-LICENCIA.txt`
(incluido en el instalador y en la carpeta portable).
