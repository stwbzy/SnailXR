# Escritorio en VR como capa nativa del Quest (opción 3)

Fecha: 2026-11-23. Rama: `feat/desktop-layer-stream` (desde `main` 6e9cbef).

## Problema

Hoy el monitor dentro de VRChat (`DESKTOP_OVERLAY_V1`) se compone en el PC
dentro de los ojos (3200×1792 SBS). El escritorio de 1920×1080 termina con
unos ~730 px efectivos de ancho tras tres remuestreos (escritorio → ojo →
encoder → reproyección del Quest). El filtro de área quitó el aliasing, pero
sigue borroso: es un límite de resolución, no de filtrado. Además el overlay
se recodifica a 72 Hz dentro del stream de los ojos aunque el escritorio no
cambie.

## Solución

El escritorio viaja en **su propio stream de vídeo** y el Quest lo muestra en
una **capa de composición nativa** (quad), como hacen los reproductores de
vídeo:

```
PC                                         Quest
snail-capture ─► 2ª ZeroCopyVideoSession   VideoShard(stream L) ─► 2º MediaCodec
  (KMS, dmabuf)   NV12 a la resolución       ─────────────────►     │ render=true
                  elegida, HEVC, solo                               ▼
                  cuando cambia el fb       XrSwapchain de superficie Android
                                            (XR_KHR_android_surface_swapchain)
                                                    │
                                            XrCompositionLayerQuad (pose del menú)
```

- **Nitidez:** el escritorio llega 1:1 (1920×1080) y lo muestrea una sola vez
  el compositor del Quest, con su propio filtrado. No pasa por el ojo ni por
  la reproyección del stream de VR.
- **Coste:** sin conversión AHB → Vulkan en el Quest (MediaCodec escribe
  directamente en la superficie del compositor). En el PC ya no se compone el
  overlay en los ojos y el escritorio solo se codifica cuando el helper
  entrega un framebuffer nuevo.
- **Red:** un escritorio quieto no manda nada; la resolución y el bitrate
  del escritorio se pueden bajar desde el menú.

## Protocolo v0.10

Regla de compatibilidad: todo es nuevo (tag nuevo, bit nuevo, minor nuevo).
Sin `DESKTOP_LAYER_V1` negociado, el PC sigue componiendo el overlay en los
ojos como hasta ahora.

- `PROTOCOL_MINOR = 10`, `DESKTOP_LAYER_MINOR = 10`.
- Capacidad `DESKTOP_LAYER_V1 = 1<<13`.
- Mensaje `DesktopLayerStream = 33` (PC → Quest, TCP), 30 bytes fijos:

| Offset | Tamaño | Campo | Regla |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | secuencia de control |
| 4 | 4 | `stream_id u32` | `0` = no hay capa; distinto del stream principal |
| 8 | 4 | `config_revision u32` | no cero si hay capa, `0` si no |
| 12 | 8 | `initial_frame_id u64` | primer frame del stream |
| 20 | 1 | `codec u8` | `CodecId` (1 AVC, 2 HEVC); `0` sin capa |
| 21 | 1 | `reserved u8` | `0` |
| 22 | 2 | `width u16` | ancho codificado, par, 64–4096; `0` sin capa |
| 24 | 2 | `height u16` | alto codificado, par, 64–4096; `0` sin capa |
| 26 | 4 | `source_id u32` | monitor capturado (`0` sin capa) |

- Los frames usan `VideoShard` con ese `stream_id` y su propia secuencia de
  vídeo. El Quest los separa por `stream_id`.
- Recuperación: el Quest manda `KeyframeRequest` con el `stream_id` de la capa
  (también al terminar de configurar el decodificador, para no depender del
  orden TCP/UDP). El PC responde con un IDR de la capa.
- Sin `VideoFeedback` ni telemetría propia para la capa en esta versión.

### Ajustes nuevos (`SETTINGS_V1`, se listan con `DESKTOP_LAYER_V1`)

| ID | Clave | Tipo | Valores | Aplica |
| ---: | --- | --- | --- | --- |
| 22 | `DESKTOP_RESOLUTION` | Enum | 0 nativa, 1 900p, 2 720p, 3 540p (nunca escala hacia arriba) | Live |
| 23 | `DESKTOP_BITRATE_KBPS` | U32 | 2.000–50.000 en pasos de 1.000; 20.000 por defecto | Live |

Ambos valen para el escritorio en VR (capa) y para el modo escritorio.

## PC (`snail-server`)

1. `DesktopLink`: estado de la capa pedido por la red (overlay visible +
   `DESKTOP_LAYER_V1` negociado) y ajustes de resolución/bitrate.
2. `frame_host`: segunda `ZeroCopyVideoSession` (mono, tamaño del escritorio
   escalado) creada al abrir la capa y cerrada al cerrarla. `DesktopCapture`
   registra los dmabuf en las dos sesiones (fd duplicado). Codifica cuando
   llega un fb nuevo o hay petición de IDR. Si la capa está activa, el overlay
   **no** se compone en los ojos.
3. Segundo buzón (`LiveVideoMailbox`) para la capa. El hilo de red lo vacía
   con `send_live_frame_compact` usando el `stream_id` de la capa y su propia
   secuencia; manda `DesktopLayerStream` al empezar, al reconfigurar y al
   parar; enruta los `KeyframeRequest` por `stream_id`.

## Quest (`snail-quest` + `snail-openxr-client`)

1. `snail-openxr-client`: activa `XR_KHR_android_surface_swapchain` si existe.
   El cliente pide una superficie (`OverlayFrameOutput::surface_layer`, tamaño
   + pose + tamaño en metros). El bucle crea la swapchain, obtiene el
   `ANativeWindow` (JNI `ANativeWindow_fromSurface`) y lo devuelve en
   `OverlayFrameInput`. Compone un `XrCompositionLayerQuad` con ella después
   de la proyección y antes de los quads del menú. La destruye solo cuando el
   cliente deja de pedirla (después de parar el decodificador).
2. `snail-quest`: hilo `snailxr-layer-dec` con un `AMediaCodec` configurado
   sobre esa ventana; entrada desde un buzón de frames completos de la capa
   (protege keyframes); `releaseOutputBuffer(render=true)`.
3. `network.rs`: `DesktopLayerStream` crea/para el ensamblador de la capa;
   los `VideoShard` con su `stream_id` van a ese ensamblador; pérdidas →
   `KeyframeRequest` de la capa.
4. Menú: la pantalla en VR se dibuja con la capa nativa cuando hay stream de
   capa y un primer frame decodificado; mientras tanto (o con un PC viejo) se
   sigue usando la composición en el PC. Pestaña **Display**: "Resolución del
   escritorio" y "Bitrate del escritorio".

## Capa en espera (2026-12-19)

Crear la capa al abrir la pantalla dejaba un instante en el que el PC la
componía en los ojos, plana y opaca, y después un hueco sin pantalla. Ahora:

- El PC abre el encoder al conectar el juego y lo conserva con la pantalla
  oculta. Oculta no captura, no codifica y no envía nada.
- El Quest conserva la superficie y el `AMediaCodec`. Al cerrar vacía el códec;
  al abrir no muestra nada hasta renderizar un frame recibido después.
- Cada apertura empieza con un IDR. Nunca se vuelve a mostrar una imagen vieja.
- Si la capa falla, o aún no está lista, se compone en los ojos como antes.
- `SNAILXR_OPEN_TRACE=1` imprime en el servidor los tiempos de cada apertura.

## Pruebas

- Vectores de bytes de `DesktopLayerStream` (v0.10) y rechazo en v0.9.
- `message_permitted` exige `DESKTOP_LAYER_V1`; matriz de compatibilidad con 0.10.
- Servidor: sesión sin el bit no recibe el mensaje ni el stream de capa y
  sigue componiendo el overlay; con el bit, el stream de capa usa otro
  `stream_id` y los `KeyframeRequest` se enrutan.
- Quest: separación por `stream_id`, ensamblador de capa, `KeyframeRequest` de
  capa; modelo del menú para los dos ajustes.
- Hardware: VRChat + monitor abierto. Comparar la nitidez, `vk`/`vaapi`, los
  `stale` y el tráfico con el monitor quieto y en movimiento.
