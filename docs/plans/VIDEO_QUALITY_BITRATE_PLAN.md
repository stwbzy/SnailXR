# Plan: más calidad de vídeo sin más latencia (`VQ-0`…`VQ-5`)

**Estado:** VQ-1, VQ-2 y VQ-3 (servidor) hechos y VQ-0 en parte (rama `feat/vq-frame-budget`). En el visor: VQ-1 confirmado (243 Mbps pedidos, 67–88 enviados, ~28 ms); VQ-2 no se notó en una prueba corta; VQ-3 se vio borroso y se queda apagado. VQ-4, descartado con VQ-3. VQ-5, probado en el visor el 2026-12-22: no se nota a la vista, pero baja a la mitad la carga de GPU del visor. 2026-12-22, sobre `main` @ `f80702b`.
**Problema:** por encima de ~80 Mbps la imagen no mejora y la latencia sube; con nieve y luces de colores se ve «dañada».
**Datos y scripts:** `~/.local/share/snailxr/checkpoints/2026-12-21_calidad_bitrate/`.
**Relacionados (repo de desarrollo):** `NATIVE_QUEST_QUALITY_PLAN.md`, `COLOR_10BIT_QUALITY_PLAN.md`.

## 1. Diagnóstico

### 1.1 El color se pierde antes del códec
El vídeo viaja en 4:2:0: un solo color por cada 2×2 píxeles. Escena sintética 3200×1792 (nieve, pinos, luces de 1–3 px de radio), encoder real de la A750:

| Caso | kB/frame | PSNR RGB | PSNR en luces de color |
|---|---|---|---|
| 4:4:4, sin códec | – | 52,0 | **52,3** |
| 4:2:0, sin códec | – | 39,4 | **21,3** ← techo |
| AV1 61 Mbps | 157 | 31,2 | 17,5 |
| AV1 93 Mbps | 224 | 32,7 | 19,0 |
| AV1 130 Mbps | 272 | 33,6 | 19,6 |
| AV1 200 Mbps | 395 | 35,3 | 20,3 |

El bitrate solo acerca las luces a 21,3 dB. 10 bits da lo mismo que 8 a partir de 93 Mbps (sirve para degradados, no para esto).

### 1.2 La latencia la ponen los kB por frame al decodificar
Telemetría real del 21-dic, AV1 3200×1792, tramos a ≥50 fps (medianas; mundos y momentos distintos):

| Mbps | kB/frame | decode p50/p95 | encode p50 | e2e p50 |
|---|---|---|---|---|
| 61 | 95 | 5,8 / 7,4 ms | 5,7 ms | 29,6 ms |
| 93 | 173 | 8,8 / 10,7 ms | 8,6 ms | 39,8 ms |

A 130 Mbps solo hay ~1 min, con el juego a 20–31 fps: decode p95 ~13 ms.
Regla aproximada: `decode ≈ 2,3 ms + 0,037 ms × kB`. La red no es el límite: 0 ppm de pérdida, RTT 2,5 ms, reensamblado 2,1 → 2,7 ms.

### 1.3 Con el juego a menos de 72 fps no se usa el bitrate pedido
El control de tasa recibe siempre el refresco (`fps_num()` = 72; `submit_fps_misc`), no los fps reales. Cada frame recibe `bitrate/72`.
En la prueba a 66 Mbps el juego iba a 24–35 fps: salieron **~30 Mbps reales**. A menos fps hay más movimiento entre frames, así que justo ahí hacen falta más bits por frame.
En el banco (juego a 30 fps, 66 Mbps), decirle los fps reales sube +3,2 dB, pero con 331 kB/frame (~14 ms de decode): hay que ponerle tope.

### 1.4 Otras pérdidas
- Con `ffmpeg`, el nivel de calidad 1 daba +0,3 dB. Con nuestro encoder cuesta 6 ms: descartado (ver VQ-1).
- Quest: la conversión AHB→Vulkan cuesta 4,5 ms p50 y 13,5 ms p95, con cualquier bitrate.

## 2. Fases

### VQ-0 · Medir bien (sin cambios visibles)
- **Hecho.** `TELEM` añade `real=` (Mbps reales) y `video=(fps kB=p50/p95/max budget cap limit)`.
- **Hecho.** Banco con nuestro encoder: `tools/video_quality/` y `crates/snail-gpu/examples/vq_bench.rs`.
- Pendiente: captura real de un mundo navideño y `base_q_idx` medio.
- Pendiente, en el Quest: decode por kB, AV1 frente a HEVC, mismos frames. A igual tamaño dan la misma calidad en el banco (157 kB: 31,2 dB; 161 kB: 31,5 dB), así que gana el que decodifique antes.

### VQ-1 · Presupuesto por frame (sin cambio de protocolo) — hecho
`apps/snail-server/src/frame_host/budget.rs`. Solo cambia el servidor, y solo con VA-API.
- Bytes por frame = `min(bitrate / fps reales, tope)`. Se aplica con `set_rc_bitrate_bps`, que no toca el bitrate negociado ni el nivel AV1. Cambia en un frame, sin keyframe.
- Tope inicial a 72 Hz: 140 kB (≈ 80 Mbps). Luego sigue el decode p95 del Quest: objetivo 72 % del intervalo y ≤ 10 ms. Nunca baja de lo que darían 60 Mbps a fps completos, ni pasa de 260 kB.
- En modo sueño no compensa los fps que se quitan a propósito.
- Comparar en vivo: `budget on|off` y `budget`. Arrancar sin él: `SNAILXR_FRAME_BUDGET=off`.

Banco con nuestro encoder (AV1, 3200×1792):

| Caso | kB/frame | PSNR RGB | Luces | Encode p50/p95 |
|---|---|---|---|---|
| 61 Mbps, juego a 30 fps, antes | 128 | 29,9 | 15,5 | 8,5 / 8,9 ms |
| 61 Mbps, juego a 30 fps, **ahora** | 165 | **30,9** | **16,8** | 8,7 / 9,4 ms |
| 200 Mbps a 72 fps, antes | 332 | 34,6 | 20,0 | 8,5 / 8,9 ms |
| 200 Mbps a 72 fps, **ahora** | 160 | 31,4 | 17,6 | 8,4 / 9,3 ms |

En la segunda pareja se cambia PSNR por latencia: según la fórmula de 1.2, de ~14,6 a ~8,2 ms de decode.
En escenas difíciles AV1 se pasa del presupuesto (165 kB con 140 pedidos); el ajuste por decode lo corrige.

Probado y descartado:
- **Nivel de calidad 1:** +0,3 dB, pero el encode sube de 8,4 a 14,7 ms.
- **HRD corto (100–200 ms):** ni menos picos ni más calidad.
- **Límite de tamaño por P-frame:** cuando actúa, el driver codifica dos veces (9 → 17 ms), más de lo que ahorra el Quest.

**Puerta, pendiente en el visor:** encode p95 ≤ +1 ms con la GPU saturada; decode p95 dentro del objetivo aunque se pidan 200 Mbps.

### VQ-2 · Color mejor sin cambiar el protocolo — hecho, apagado por defecto
Solo cambia el servidor. Dos piezas que se encienden juntas con `chroma fine` (en vivo) o `SNAILXR_CHROMA=fine` (al arrancar):
- **Croma `fine`** (`fine_chroma.comp`, segundo pase del compositor): realza el color para compensar el suavizado con que el Quest lo reconstruye (×1,5) y calcula el brillo de cada píxel sabiendo qué color le va a llegar. Sirve con cualquier encoder, en 8 y 10 bits.
- **Más bits al color** en VA-API: U y V se cuantizan 8 pasos más finos (`delta_q` en AV1, `pps_cb/cr_qp_offset` en HEVC). iHD lo respeta en los dos. Otro valor: `SNAILXR_ENC_CHROMA_BOOST=1..12`; con 12 ya pierde brillo.

El cambio en vivo produce un keyframe con VA-API. Con `fine` no actúa el núcleo HSAA → NV12 experimental (`SNAIL_HSAA_NV12`).

Banco (3200×1792, 72 fps). ΔL y ΔC son el error de brillo y de color en las luces y su borde, en CIELAB; menos es mejor:

| Caso | kB/frame | PSNR RGB | Luces | ΔL | ΔC |
|---|---|---|---|---|---|
| AV1 61 Mbps, antes | 115 | 30,1 | 16,0 | 6,4 | 13,1 |
| AV1 61 Mbps, **fine** | 126 | 30,6 | **20,0** | 5,2 | **7,3** |
| AV1 93 Mbps, antes | 196 | 32,0 | 18,3 | 4,8 | 9,0 |
| AV1 93 Mbps, **fine** | 184 | 32,0 | **22,2** | 3,9 | **5,2** |
| HEVC 61 Mbps, antes | 106 | 30,0 | 16,5 | 6,7 | 12,3 |
| HEVC 61 Mbps, **fine** | 106 | 29,9 | **19,6** | 6,3 | **8,2** |
| AV1 10 bits 61 Mbps, antes | 134 | 31,0 | 17,6 | 5,3 | 10,3 |
| AV1 10 bits 61 Mbps, **fine** | 134 | 31,3 | **21,6** | 4,3 | **5,8** |

- A 93 Mbps las luces pasan del techo de 21,3 dB de 1.1: ese techo era del promedio 2×2, no del 4:2:0 en sí. Sin códec, el realce ×1 llega a 24,6–24,9 dB; 4:4:4, a 52.
- Coste: +0,3–0,5 ms de GPU en la A750 (con otro juego abierto); el encode no cambia.
- `sharp` (lo que ya había) mejora menos: luces +0,7 dB y ΔC −5 % a 61 Mbps.
- La fila de 10 bits es de una tanda corta (24 frames): solo comparar entre sí.

**Puerta, pendiente en el visor:** A/B con `chroma fine|off` mirando luces, texto de colores y bordes (que el realce no deje halos), y +0,5 ms de GPU aceptables con el juego saturándola. Supone que el Quest interpola el croma (`LINEAR`, `MIDPOINT`), como pide el cliente.

### VQ-3 · Foveado con lienzo más pequeño — hecho, no pasó en el visor
> **2026-12-23:** `canvas small|full` ya no existe. El lienzo lo decide el porcentaje de vídeo foveado (`snail_core::foveated_canvas`): el centro conserva 1,25 veces los píxeles de la imagen lineal, así que solo se recorta desde un 30 % (al 80 %, a la mitad de píxeles) y los bordes se desenfocan aparte. Lo que sigue es el experimento original.

`canvas small|full` en vivo (apagado de fábrica, no se guarda, reinicia el stream). Sin protocolo ni APK nuevos: el visor ya deshace la curva v1 con cualquier tamaño y ajusta su swapchain a la densidad del centro, pero solo con `stream_sized_swapchain` encendido.
- Lienzo de 1280×1440 por ojo en vez de 1600×1792 (`snail_core::small_canvas`, 64 % de los píxeles). El juego sigue dibujando al mismo tamaño.
- Usa el preset de `foveated_encoding`; si está en `off`, `balanced` (centro a 1,16× de densidad, bordes a 0,44×).

Banco (AV1, rc 77 Mbps, imagen real de VRChat *December Glow* reducida y repetida en espejo, 2000×2224 por ojo, 24 frames). PSNR RGB contra la imagen del juego:

| Lienzo por ojo | kB | encode p50 | Tercio central | Mitad central | Todo |
|---|---|---|---|---|---|
| 1600×1792 (hoy) | 107 | 6,8 ms | 35,3 | 34,6 | 28,3 |
| 1104×1232, 0,55 | 105 | 3,5 ms | 35,7 | 34,0 | 25,9 |
| **1280×1440, 0,55** | 110 | 4,3 ms | **36,1** | **34,8** | 26,4 |
| 1440×1616, 0,55 | 117 | 5,6 ms | 36,5 | 35,4 | 27,0 |
| 1600×1792, 0,55 | 114 | 5,8 ms | 36,7 | 35,7 | 27,5 |
| 1280×1440, 0,42 | 107 | 3,9 ms | 36,4 | 35,0 | 26,1 |

- El centro gana porque el juego dibuja más píxeles de los que caben en 1600×1792. Con un juego a escala 100 o menos la ganancia será menor: en la escena sintética, dibujada justo a 1600×1792, el lienzo mínimo (1104×1232) **perdía** 1,8 dB también en el centro. Por eso se descartó.
- Descartado también el centro 1:1 con bordes a la mitad del plan original: pedía protocolo nuevo.

**Visor, 2026-12-21: no pasa.** El usuario lo ve claramente más borroso (sin precisar si centro o bordes). VRChat a 72 fps, escala 150, 71 Mbps, tramos cortos (10-40 s): e2e p50 27,4 → 24,4 ms, encode 5,3 → 3,8 ms, decode 6,9 → 6,0 ms. Se queda apagado.
- El usuario ya tenía encendido «Tamaño 1:1» (`stream_sized_swapchain`), así que no se debe al swapchain: es el propio recorte de píxeles. Descartado, y con él VQ-4, que partía de este lienzo (sobre el de hoy serían 8,6 Mpx, +50 %).

### VQ-4 · Color completo en el centro — descartado (partía del lienzo de VQ-3)
- El decodificador del Quest no ofrece 4:4:4 según el plan de color (confirmar en VQ-0). Se envían U y V a resolución completa **solo del centro**, empaquetados como luma en el mismo frame: un decodificador, sin sincronizar dos flujos.
- Con VQ-3: 3,23 + 2,87 = 6,10 Mpx, +6 % sobre hoy.

| Banco | kB/frame | Centro RGB | Luces del centro |
|---|---|---|---|
| Hoy, 93 Mbps | 224 | 33,0 | 19,4 |
| Foveado + color, 61 Mbps | 143 | 31,3 | **23,1** |
| Foveado + color, 93 Mbps | 195 | 32,6 | **23,8** |

- Medido como dos flujos; el empaquetado en uno está por medir. El Quest recompone el color en `sample_external.comp`.
- Visores antiguos siguen en 4:2:0. **Puerta:** decode p95 ≤ hoy a 61 Mbps + 1 ms y mejora visible en A/B a ciegas.

### VQ-5 · Conversión en el Quest en un solo pase
Hecho y probado en el visor (`direct_present.rs`). «Imagen directa» en Avanzado, o `single_pass_present=on`; apagado de fábrica. APK nuevo, mismo servidor y protocolo.
- Hoy cada frame se escribe y se vuelve a leer como `rgba16f`: 2 × 46 MB a 3200×1792, unos 6,6 GB/s a 72 Hz (calculado, no medido). Ahora se dibuja la imagen del decodificador en el swapchain.
- Cada imagen se dibuja **una vez** y se devuelve al decodificador. Si no llega otra, se sigue mostrando la misma imagen del swapchain, sin redibujar.
- Se convierte como antes con desenfoque de cristal, SSW (5 s desde el último warp), escritorio o la proyección oculta.
- Si el tamaño del swapchain no es el del stream, el filtrado pasa de luz lineal a sRGB (diferencia mínima; con «Tamaño 1:1» no hay).
- Prueba en la A750: BT.709 con 0,7 niveles de 255 de error máximo, recorte, foveado y dither.
- El `ahb` de la telemetría pasa a ser solo la espera al decodificador: no compararlo con el de antes. El tiempo de GPU sale en logcat (`single-pass present: gpu avg`).

**Resultado en el visor (2026-12-22, unos 8 min apagada y 7 encendida, AV1 a 71 Mbps, juego a ~58 fps):** el usuario no nota diferencia.

| VrApi | Apagada | Encendida |
|---|---|---|
| Tiempo de GPU de la app (mediana) | 2,93 ms | 1,04 ms |
| Uso de GPU | 29 % | 15 % |
| Refrescos perdidos (`Stale`) | 20 | 0 |
| Temperatura de la batería | 40 °C | 40 °C |

- No es un A/B alternado: los tramos son seguidos y la escena pudo cambiar. La GPU ya iba a su frecuencia mínima (492 MHz).
- Sin comprobar a propósito: parpadeos al abrir el menú, cambiar de bitrate o códec o reconectar.
- Sin hacer: averiguar el p95 de 13,5 ms.

## 3. Orden
VQ-0 → VQ-1 → VQ-2 → VQ-3 → VQ-5. VQ-4 no se hace: partía del lienzo de VQ-3.

## 4. Descartado
- **Subir el máximo de bitrate:** más decode y el mismo techo de color.
- **Cambiar el transporte:** no hay pérdida que arreglar.
- **Suavizar la nieve antes de codificar:** quita justo lo que se quiere ver.

## 5. Límites de estos datos
PSNR no es percepción. La escena es sintética y con luces muy pequeñas (peor caso para 4:2:0). `ffmpeg` usa el mismo driver, no exactamente nuestras cabeceras. La fórmula de decode sale de tres puntos.
