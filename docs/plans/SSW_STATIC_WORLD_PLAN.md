# Plan SSW-16…22: el mundo estático no se adivina, se reproyecta

Estado (2026-12-03): **SSW-16 implementada** (§8); SSW-17…22 sin empezar. Base: `main` @ `7fcfbe0` (SSW-0…14 ya
dentro). Contexto: [plan SSW](SSW_SYNCHRONOUS_SPACEWARP_PLAN.md),
[SSW-10…15](SSW_64W_FIXES_PLAN.md), [RFC-0007](../rfcs/RFC-0007-SYNCHRONOUS-SPACEWARP.md),
[ADR-0011](../decisions/ADR-0011-SSW-PC-ESTIMATION-HEADSET-SYNTHESIS.md).

Problema: con SSW activo siguen viéndose discrepancias en lo estático y en las líneas rectas
(marcos, suelos, columnas, menús).

## 1. Causa

**El estimador solo compensa el giro de la cabeza, nunca su traslación.** `SswFrame` lleva
`orientation` y no `position` (`ssw_send.rs`), y el pre-warp es una homografía de rotación
(`geometry.rs::prewarp_rotation`). La cabeza casi siempre se traslada: al girarla, los ojos
describen un arco alrededor del cuello, y con el stick se mueve la cámara entera. Por el
paralaje, un mundo quieto «se mueve» en la imagen y SSW lo trata como cientos de objetos
sueltos:

1. **Un vector independiente por bloque de 16 px.** En una pared lisa o a lo largo de una
   línea el vector es ambiguo (problema de apertura). Cada bloque elige algo distinto y la
   malla dobla la línea que los cruza.
2. **Los dos ojos se estiman por separado.** Sus errores no coinciden, y eso equivale a una
   profundidad que tiembla.
3. **El ruido cambia en cada frame**, así que además parpadea a la frecuencia del juego.
4. **Las anclas de SSW-14 casi no actúan.** Exigen `mv = 0` exacto. En la prueba de abajo
   cubren entre el 0 % y el 13 % de los bloques de un mundo completamente quieto.
5. **El visor extrapola en línea recta un movimiento que ya conoce.** En el refresco
   sintético sabe dónde está la cabeza, pero usa `r · mv`.

**Por qué el laboratorio no lo vio:** todas las escenas de `ssw-lab` están en ángulos del
mundo, sin distancia. No hay traslación ni paralaje, y `position` está marcada como «unused
until PR-10».

### 1.1 Medición

Prototipo desechable en CPU (copia en `~/.local/share/snailxr/ssw-prototipo-paralaje/`, fuera
del repo). Usa el estimador (`Scan::Parallel`) y la malla reales sobre una habitación
**totalmente estática** con líneas, suelo de tablones, columna y panel de texto. Dos ojos,
640×720 de luma por ojo, 72 Hz, media frecuencia. Los errores geométricos están en píxeles
codificados frente a la geometría verdadera (RMS), en bloques sin borde de profundidad:

- **error**: distancia al desplazamiento correcto.
- **curva**: diferencia de error entre bloques vecinos de la misma superficie (dobla líneas).
- **parpadeo**: cambio del error entre un frame sintético y el siguiente.
- **estéreo**: diferencia horizontal de error entre los dos ojos.

| Caso | Método | error | curva | parpadeo | estéreo | PSNR | PSNR texto |
|---|---|---:|---:|---:|---:|---:|---:|
| Vaivén lateral, máx. 0,13 m/s | ATW | 0,45 | 0,01 | 0,02 | 0,00 | 24,99 | 15,79 |
| | SSW actual | **1,28** | **0,56** | **0,98** | **0,70** | 27,53 | 18,86 |
| | profundidad + pose | 0,06 | 0,04 | 0,03 | 0,03 | 28,07 | 19,14 |
| Vertical y adelante/atrás | ATW | 0,47 | 0,01 | 0,04 | 0,01 | 26,33 | 17,12 |
| | SSW actual | **0,73** | **0,43** | **0,77** | **0,57** | 29,38 | 20,77 |
| | profundidad + pose | 0,19 | 0,05 | 0,05 | 0,01 | 29,52 | 20,73 |
| Giro de 60°/s con cuello | ATW | 0,42 | 0,01 | 0,05 | 0,13 | 25,74 | 17,12 |
| | SSW actual | **1,28** | **0,66** | **1,30** | **0,72** | 25,98 | 17,48 |
| | profundidad + pose | 0,10 | 0,03 | 0,12 | 0,04 | 26,35 | 17,90 |
| Stick, 2 m/s | ATW | 5,99 | 0,25 | 0,04 | 0,23 | 19,51 | 10,99 |
| | SSW actual | 3,14 | 1,10 | 1,38 | 1,19 | 25,91 | 15,48 |
| | profundidad + cámara estimada | 1,40 | 1,04 | **1,52** | **1,52** | 27,11 | 17,81 |

Qué dicen los números:

- Con la cabeza en movimiento, la ondulación y el parpadeo bajan **entre 8 y 38 veces**.
- El PSNR apenas delata el problema (de +0,1 a +0,5 dB): una línea doblada medio píxel casi no
  cuenta. **Hay que medir geometría.** Parte del error de SSW cae en zonas lisas y no se ve;
  se ve donde una línea las cruza.
- **Suavizar el campo actual no sirve** (medido): un ajuste afín robusto de 9×9 bloques deja
  el error en 1,33 / 0,75 / 1,26 px y empeora la curva. Falta información, no filtro.
- **El stick no está resuelto.** El p95 del error baja de 7,2 a 1,3 px, pero el parpadeo y el
  estéreo salen algo **peor** que hoy: quedan pocos bloques muy malos. La cámara estimada se
  queda corta un 5–14 % (48–53 mm de 56). Es la fase con más riesgo.

**Límites de la prueba:** una sola escena sintética, sin objetos en movimiento, espejos ni
transparencias. No se ha medido nada en GPU ni con VRChat real.

## 2. Idea

Separar las **tres causas** de movimiento y tratar cada una con lo que mejor la conoce:

| Causa | Quién la conoce | Cómo se aplica |
|---|---|---|
| Cabeza (giro y traslación) | el **visor**, en cada refresco | pose real + profundidad |
| Cámara del juego (stick, giro suave) | nadie, pero es **un solo** movimiento rígido | 6 números por frame, ajustados en el PC |
| Objetos (avatares, manos) | nadie | el campo 3DRS de hoy, **solo** en los bloques que las otras dos no explican |

```text
PC    luma izq+der N, N−1 ─► profundidad inversa por bloque (estéreo + movimiento)
                          ─► regularización por planos
                          ─► cámara del juego (6 números)
                          ─► 3DRS solo sobre el residuo ─► clase por bloque
        campo v2 = profundidad + clase + vectores de los que se mueven + cámara
Visor desplazamiento = paralaje de la pose REAL del refresco
                     + r · (cámara del juego + vector de objeto)
```

**Por qué es preciso.** La profundidad sale del **estéreo**, que tenemos en cada frame. Los
ojos están a 64 mm y la cabeza se mueve unos 4 mm por intervalo a 0,15 m/s, así que el error
de emparejamiento se divide entre unas 15 veces al convertirlo en desplazamiento.

**Por qué las líneas quedan rectas.** En un plano 3D, la profundidad inversa es una función
**afín** de las coordenadas de imagen. Ajustar planos locales obliga a que paredes, suelos y
menús se deformen como una sola pieza.

**Por qué no tiemblan los ojos.** Ambos usan la misma geometría y la misma pose.

**Por qué es eficiente.**

- *PC:* búsqueda 1D (unos 48 niveles). 14 400 bloques × 48 niveles × 144 píxeles ≈ 100 M de
  muestras, y menos con pirámide o con la profundidad anterior como candidata. Objetivo:
  ≤ 1,0 ms adicionales en la A750, **por medir**.
- *Red:* los planos se predicen con `izquierda + arriba − diagonal`, que deja residuos casi
  nulos. Los vectores solo viajan en bloques móviles. Objetivo: no superar los bytes de hoy.
- *Visor:* la misma clase de malla; cambia la fórmula del vértice, no hay pasadas nuevas.

Sigue cumpliendo ADR-0011: solo usa el color que entrega el juego, sin profundidad de VRChat
y sin API de Meta o Qualcomm. Es el PR-10 que quedó pendiente, pero **como base de la
síntesis** y no como mejora de pliegues.

### 2.1 Descartado

| Alternativa | Motivo |
|---|---|
| Más suavizado, mediana o anclas sobre el campo 2D | El suavizado, medido, no reduce el error; el resto no añade información |
| Bloques de 8 px | Cuatro veces más datos y menos textura por bloque: más ambigüedad |
| Detector de líneas con restricciones de rectitud | Más caro y frágil; los planos ya lo dan |
| Red neuronal de flujo o profundidad | Coste de GPU justo cuando la GPU va saturada |
| Interpolar entre dos frames reales | Añade al menos un intervalo de latencia |
| `XR_KHR_composition_layer_depth` como vía principal | Según Meta, su timewarp posicional solo se activa con AppSW; y no es portable |

## 3. Fases (un PR cada una)

### SSW-16 — Laboratorio con paralaje y métricas de geometría (`ssw-lab`)

**Va primero: sin esto se afina a ciegas.**

- Escenas 3D de dos ojos: `room-sway`, `room-bob`, `room-neck-yaw`, `room-stick`,
  `room-smooth-turn`, `room-hand` (mano o avatar delante del menú) y `room-flat` (casi sin
  textura).
- Verdad de profundidad opcional en `Sequence` y métricas `error`, `curva`, `parpadeo` y
  `estéreo`, también en los bordes de profundidad, que el prototipo excluía.
- Nitidez del texto, real frente a sintético: un desplazamiento sub-píxel con muestreo
  bilineal puede emborronar uno de cada dos refrescos. Es una sospecha, sin medir.
- **Grabación de VRChat real** con `ssw-record` (ya guarda `position`): 10 s andando, girando
  y quieto ante un menú. No he encontrado ninguna en este PC.
- *Salida:* la tabla de §1.1 reproducida para el SSW actual, dentro de los tests.

### SSW-17 — Profundidad estéreo de referencia en CPU (`snail-ssw`)

- `depth.rs`: coste izquierda↔derecha por profundidad inversa, más el frame `N−1` con la
  traslación conocida. Este último ayuda con las líneas horizontales, que el estéreo no ve.
- Agregación en 8 direcciones (SGM, la del prototipo) frente a propagación de planos tipo
  PatchMatch, que encaja mejor en la GPU: se elige con números del laboratorio.
- Subpíxel, planos por IRLS, comprobación izquierda↔derecha y candidata temporal.
- Verificar primero que VRChat entrega ojos paralelos con el IPD y los FOV que suponemos. Si
  no, se rectifica antes.
- *Salida:* en `room-sway`, `-bob` y `-neck-yaw`, error ≤ 0,25 px, curva ≤ 0,08 y
  estéreo ≤ 0,08.

### SSW-18 — Cámara del juego y clases de bloque (`snail-ssw`)

- 6 grados de libertad (el prototipo solo ajustó 3) por alineación directa de la imagen:
  mínimos cuadrados robustos de grueso a fino, los dos ojos juntos y dos arranques, cero y el
  valor anterior.
- Solo se acepta si baja claramente el coste frente a «solo cabeza». Si no, vale cero: el
  prototipo inventó 1–2 mm en el caso vertical.
- Corregir el defecto del 5–14 % con el stick y los bloques malos que deja.
- Clases: `estático`, `móvil` (3DRS sobre el residuo), `pegado a la cabeza` (HUD) y `sin dato`
  (hereda el plano vecino). Con histéresis temporal para que no parpadeen.
- *Salida:* `room-stick` mejor que hoy en **las cuatro** métricas; `object`, `crossing`,
  `yaw-object` y `text` sin perder más de 0,3 dB.
- **Puerta:** si el stick no llega, se sigue con SSW-19…21 usando el 3DRS actual mientras la
  cámara del juego se mueva, y la profundidad solo para la cabeza.

### SSW-19 — Protocolo: campo v2 (RFC-0007, `snail-protocol`)

- Capacidad `SSW_V2` (siguiente bit libre) y minor nuevo. **v1 se mantiene** para visores
  antiguos.
- Por bloque: profundidad inversa de unos 12 bits y clase de 2 bits; vector solo si es
  `móvil`. Por frame: 6 `f32` de cámara.
- Predictor de plano más zero-run. El presupuesto y la bajada a 32 px siguen igual.
- *Salida:* ida y vuelta, entradas malformadas rechazadas y bytes p95 ≤ v1 en el laboratorio.

### SSW-20 — Malla por profundidad en el visor (`snail-openxr-client`, `snail-quest`)

- Vértice = proyección con la **pose real** del refresco, más `r` por cámara y objeto.
- Orden por profundidad real, en lugar de «lo más rápido va delante».
- Esquinas unidas dentro de una superficie y **separadas** en los saltos de profundidad; el
  hueco lo rellena el fondo.
- La capa se envía con la orientación de N y la posición **ya corregida**, para que el runtime
  no la corrija otra vez.
- **Evitar un salto real ↔ sintético.** El frame real se muestra con un pequeño error de
  posición, porque la pose se predice a +105 ms. Si solo se corrigiera el sintético, la imagen
  saltaría a 36–45 Hz. En esta fase se corrige **desde la pose de la primera presentación**,
  así que la secuencia es continua.
- Referencia en CPU y test en la A750, como ahora.
- *Salida:* `warp_gpu_us_p95` sin subir más de un 15 % en el Quest.

### SSW-21 — Estimador en GPU y conexión al servidor (`snail-gpu`, `snail-server`)

- Shaders de SSW-17 y 18 con paridad con la CPU; `position` en `SswFrame`.
- Con la GPU saturada: primero menos niveles de profundidad, luego profundidad cada dos frames
  (reutilizando la anterior reproyectada). Nunca retrasa el vídeo.
- Ajuste `ssw_field = v1 | v2` para comparar con el visor puesto. v1 por defecto hasta que el
  usuario dé el visto bueno.
- *Salida:* ≤ 1,0 ms adicionales en la A750 a 1280×1440 por ojo.

### SSW-22 — Comodidad (después de la primera prueba en el visor)

- **Corrección posicional también en frames reales**, con el campo del frame anterior si el
  suyo no ha llegado. Debería reducir además el «flotar» del mundo por la latencia Wi-Fi.
- Filtro más nítido (Catmull-Rom) si SSW-16 confirma el emborronado alterno.
- Bajar suavemente a ATW por bloque, no por frame entero, donde la confianza se hunda.

## 4. Orden

```text
SSW-16 ─► SSW-17 ─► SSW-18 ─► SSW-19 ─┬─► SSW-20 ─┐
                                      └─► SSW-21 ─┴─► prueba A/B en el visor ─► SSW-22
```

SSW-16…18 son CPU y laboratorio: sin riesgo para lo que hoy funciona, y dicen si el resto
merece la pena antes de tocar el protocolo o el visor.

## 5. Riesgos

| Riesgo | Qué se hace |
|---|---|
| Espejos, cristales, partículas: la profundidad estéreo no vale | Si el modelo estático no explica el bloque, pasa a `móvil` (3DRS, como hoy) |
| Líneas horizontales largas, ambiguas en estéreo | Movimiento vertical, dato temporal y plano vecino; escena `room-bob` |
| Paredes sin ninguna textura | Heredan el plano vecino; escena `room-flat` |
| El juego no renderiza con la pose o el IPD que suponemos | Comprobación en SSW-17 con una grabación real, antes de construir encima |
| Clases que cambian de un frame a otro | Histéresis; `room-hand` |
| Coste en una GPU ya saturada | Degradación de SSW-21 y v1 como respaldo |

## 6. Prueba en el visor (el usuario)

Mismo mundo de VRChat, `locked-half`, alternando `v1` y `v2`:

1. Quieto ante un menú, balanceando la cabeza: texto y bordes.
2. Girar la cabeza mirando marcos de puerta y columnas.
3. Andar con el stick por un pasillo con líneas.
4. Mano y láser delante del menú; un avatar que pasa por delante.
5. Espejo.

Anotar `SSW fields:`, `warp_us_p95`, `me_gpu_ms` y cuál de los dos resulta más cómodo.

## 7. Decisiones pendientes

| # | Pregunta | Propuesta |
|---|---|---|
| W1 | ¿Corregir también la posición de los frames reales (SSW-22)? | Sí, pero después de validar SSW-20 |
| W2 | ¿Mantener v1 como respaldo? | Sí, hasta una versión publicada con v2 |
| W3 | ¿Grabar VRChat con `ssw-record` antes de SSW-17? | Sí: es lo único que no se puede simular |

## 8. Resultado de SSW-16

Escenas `room-*`, métricas de geometría y nitidez, y tabla de partida en el
[README de ssw-lab](../../labs/ssw-lab/README.md). El defecto queda fijado en un test
(`known_defect_…`), que SSW-17…20 tienen que invertir. Las cifras no son idénticas a las de
§1.1 porque el FOV es el asimétrico del laboratorio, hay más frames y se aplica el
presupuesto de red.

**Corregido de paso:** `ssw-record` escribía el FOV por defecto en vez del que informa el
visor, y no guardaba el IPD. Una grabación hecha con un servidor anterior no sirve para
medir profundidad. Ahora avisa si el visor aún no ha informado.

**Hallazgos que el plan no tenía:**

1. **Al andar o girar con el stick el campo no cabe y SSW se apaga.** A 1280×1440 por ojo
   ocupa unos 26 KB; el presupuesto por defecto (2 000 kbps) deja 6,9 KB a 36 fps, y con
   bloques de 32 px tampoco cabe. El servidor aplica la misma regla (`over_budget` en
   `status`). Falta confirmarlo en VRChat: las texturas reales pueden comprimir distinto.
   Con 8 000 kbps, el laboratorio gana 6–7 dB sobre ATW.
2. **Con todo quieto, el grano de la imagen basta para mover las paredes** (0,42 px de error,
   0,53 de parpadeo): el vector cero no tiene ninguna ventaja sobre uno que encaje el ruido.
   Cuánto pesa en VRChat depende del ruido real de la imagen.
3. **El texto sintético pierde un 23–36 % de detalle** cuando la cabeza se traslada. Confirma
   la sospecha del emborronado alterno y da prioridad al filtro nítido de SSW-22.

Los tres tienen arreglo barato sobre el SSW actual, sin esperar a la profundidad. Se propone
una fase corta **SSW-16b**, antes de SSW-17: presupuesto por defecto y bajada gradual que nunca
apague el campo, preferencia por el cero en bloques sin evidencia de movimiento, y filtro
nítido en la malla (midiendo su coste en el Quest).

### Cómo grabar VRChat

La grabación tiene que ir a **frecuencia completa y estable**, sin límite de potencia y sin
`locked-half`: el laboratorio quita frames él mismo y usa los quitados como verdad.

1. Servidor de esta rama, con el visor ya conectado y VRChat en marcha.
2. `ssw off` y Auto-DRS apagado: un cambio de resolución detiene la grabación.
3. Un mundo ligero que aguante los 72 Hz. Mejor bajar la resolución que perder frames.
4. `ssw-record <carpeta nueva> 10 5` (10 s, con 5 s de margen para colocarse). Tres tomas:
   quieto ante un menú moviendo la cabeza, girando la cabeza con marcos y columnas a la
   vista, y andando y girando con el stick.

## Fuentes

- Meta, [*Developer Guide to ASW 2.0*](https://developers.meta.com/vr/blog/developer-guide-to-asw-20/):
  extrapolación más timewarp posicional con profundidad.
- Meta, [*OS Compositor*](https://developers.meta.com/horizon/documentation/unreal/os-compositor):
  el timewarp posicional solo se activa junto con AppSW.
- H. Hirschmüller, *Stereo Processing by Semi-Global Matching and Mutual Information* (2008).
- M. Bleyer et al., *PatchMatch Stereo: Stereo Matching with Slanted Support Windows* (2011).
