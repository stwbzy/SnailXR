# Red estable: plan

2027-01-01 · Base revisada: `main` @ `cfa1421` (0.4.1, la versión medida). Rama `feat/red-estable` (local, sin instalar).
**Hecho: RED-1, RED-2, RED-3 y el simulador de RED-0. Falta medir en el visor.** El freno de emergencia está aprobado (2027-01-01).
Datos: `~/Documentos/SnailXR_comparativa/resultados/`, rondas 1 y 2 (HEVC, 100 Mbps, 72 Hz, `abr=off`).

## Qué falla y por qué

| Prueba (ronda 2, una toma) | SnailXR | WiVRn | Causa |
|---|---|---|---|
| Retraso variable 10 / 20 / 40 ms | 35 / 35 / 29 img/s, 15-19 s parado | 65-66, 0 s | **A.** Caduca el reloj |
| Ancho 150 Mbps o menos | 0 img/s | 60 img/s a 150 | **B.** El keyframe no cabe en su plazo |
| Pérdida 1 / 2 / 5 % | 29 / 10 / 0,2 img/s | 34 / 27 / 17 | **C.** La paridad no protege keyframes |

### A. El reloj caduca a los 30 s (fallo, no congestión)
- La telemetría muestra lo mismo tres veces: todo llega, 0 % de pérdida, y unos 30 s después de la última
  muestra buena de RTT el servidor descarta los 144 fotogramas de cada 2 s (`late_drop`) y envía 0 Mbps.
- `ClockSyncEstimator::observe` (`snail-timing/src/sync.rs`) rechaza toda muestra con un RTT mayor que
  el mínimo + 12 ms. Las rechazadas no entran en el historial, así que el mínimo nunca sube: si la red
  cambia de retraso, no acepta ninguna más. `reset()` existe, pero este caso no lo llama.
- A los 30 s (`mapping_max_age`, `receiver.rs`) el mapa caduca y `check_tracking_deadline` lo rechaza todo.
- Aceptar sin más las muestras lentas no basta: con 40 ms de RTT la incertidumbre pasa de 20 ms y el
  límite (`max_mapping_uncertainty`) es de 15.

### B. El keyframe pesa 7 veces más y no le da tiempo a llegar
- Fotograma normal: ~170 kB. Keyframe: ~1190 kB, unos 67 ms de envío a 150 Mbps.
- El visor lo tira a los 50 ms como mucho (`maximum_incomplete_age`), o a los 30 ms del primer paquete si
  ya pasó su hora (`LATE_ASSEMBLY_NS`). Por debajo de ~200 Mbps **no puede completarse nunca**.
- El visor pide otro cada 250 ms, y cada uno vuelve a llenar la cola (`lan` 18 → 120-140 ms).
- El repartidor de paquetes (`BurstPacer`) se desactiva con fotogramas tan grandes: le salen menos de
  40 µs por tanda. El keyframe sale de golpe.
- No se sabe qué rompe el primer fotograma: hay 13 descartes antes de la primera pérdida. En el simulador, a
  150 Mbps el vídeo aguanta hasta que se pierde uno cualquiera; desde ahí ya no vuelve.

### C. Paridad XOR: una sola pérdida por grupo
Probabilidad de perder un fotograma con el porcentaje de paridad de hoy. Es cálculo, con pérdidas
sueltas e independientes, no medida:

| Pérdida | Paridad | Normal 170 kB, XOR | Keyframe 1200 kB, XOR | Los dos con Reed-Solomon |
|---|---|---|---|---|
| 0,5 % | 6,5 % | 2,3 % | 16 % | < 0,01 % |
| 1 % | 8 % | 7,2 % | 43 % | < 0,01 % |
| 2 % | 11 % | 21 % | 80 % | < 0,01 % |
| 5 % | 20 % | 57 % | 99,7 % | < 0,01 % |

Mismos datos enviados. El reenvío (`FAST_NACK`) está apagado y pide como mucho 4 trozos por fotograma.
Un keyframe pierde unos 9 con un 1 % de pérdida.

## Fases

Cada fase va en su commit local, en una worktree nueva `SnailXR_red` (`feat/red-estable`) desde `main`.
Nada se instala ni se sube sin permiso.

### RED-0 · Reproducir antes de tocar
- Ampliar `link_sim_tests.rs`: keyframes de tamaño real, cadena de referencias, petición y reintento de
  keyframe, y reloj. Redes nuevas al final de `link.rs`: `ancho-150`, `ancho-110`, `ancho-60`, `variable-20`.
- `TELEM`: keyframes enviados, pedidos y caducados; edad del reloj y muestras rechazadas; motivo de cada descarte.
- Medir la 0.4.1 tal cual con `abr=on`, con `SNAILXR_FAST_NACK=1` y con los dos (pérdida y ancho, unos
  16 min por combinación). Dice cuánto arreglan las piezas que ya existen.
- **Hecho cuando** el simulador se congela en A y en B igual que el visor.

### RED-1 · Reloj que no caduca (A)
- El mínimo de RTT sale de una ventana de tiempo, no de las muestras aceptadas.
- Con red lenta se conserva el último desfase bueno y su incertidumbre crece con la edad (deriva de los
  relojes). Se cambia por uno nuevo cuando sea mejor.
- Un reloj viejo nunca para el vídeo: con la sesión viva se envía, y se avisa en `TELEM`.
- Basta con el servidor para quitar el congelamiento. El visor usa el mismo código: entra en el siguiente APK.
- **Meta:** 10 y 20 ms durante 120 s, sin paradas y al menos el 95 % de la base.

### RED-2 · Salir del bucle de keyframes (B)
1. Visor: mientras espera un keyframe no tiene nada mejor que enseñar, así que lo espera mientras sigan
   llegando sus trozos, con tope de unos 250 ms.
2. Servidor: un solo keyframe en camino. El plazo para repetirlo sale de su tamaño y de la velocidad
   medida, no de 150 ms fijos, y crece si falla.
3. Keyframe más ligero. Objetivo: lo que cabe en ~25 ms de red, unos 300 kB a 100 Mbps. Probar en
   `vq_bench` un QP inicial más alto y un tope solo para keyframes. El tope en fotogramas normales ya se
   descartó por lento (9 → 17 ms).
4. Repartir también los keyframes, al ritmo de la red medida.
- **Meta:** 150 Mbps como la base. A 110 y 60, ninguna parada de más de 1 s.

### RED-3 · Bajar antes de llenar la cola
- Detectar la cola por el aumento de `lan` sobre su mínimo reciente. Hoy `Arrival` solo ve fotogramas
  completos y, tras bajar, espera 512 más (unos 7 s).
- Bajar de una vez a lo que la red entrega de verdad, vaciar la cola y subir poco a poco.
- Contar paridad, reenvíos y keyframes dentro del límite. Hoy 100 Mbps pedidos son unos 120 reales.
- Suelo del bitrate automático: hoy es un cuarto del pedido (25 de 100). Bajarlo a 8 Mbps.
- **Freno de emergencia** con `abr=off`: solo si la cola se dispara, y vuelve solo a tu bitrate.
- **Meta:** 110, 90 y 60 Mbps sin paradas; 30 usable (36 img/s); 10 se recupera solo.

### RED-4 · Paridad que aguanta varias pérdidas (C)
- Reed-Solomon por bloques intercalados en lugar de XOR, con biblioteca probada y licencia compatible.
  Medir antes su coste en el PC y en el Quest. Si pasa de 0,5 ms por fotograma en el visor, se replantea.
- Reenvío con mapa de bits en vez de 4 trozos, con segunda petición si queda tiempo.
  Encendido de fábrica solo si pasa las pruebas del visor.
- Protocolo v0.33 (el v0.32 es ya el texto en la RV), negociado: un visor o servidor antiguo sigue con XOR.
- **Meta:** 1 % como la base; 2 %, 50 img/s; 5 %, 36 img/s.

### RED-5 · Recuperarse sin keyframe
- Llevar E4 a la app: codificar desde el último fotograma que llegó. En el banco, con AV1, 115-147 kB en
  vez de 259-470.
- HEVC, el códec de estas pruebas, no lo tiene: primero un banco que demuestre que el driver y el Quest
  aceptan varias referencias. Si no, se queda solo en AV1.

### RED-6 · Repetir la comparación
- Red completa (unos 30 min por programa), dos tomas de SnailXR y dos de WiVRn, misma imagen compleja e
  igualando el bitrate real. Después, VRChat contigo dentro.
- **No empeorar sin estrés:** misma latencia (±1 ms), mismas imágenes/s y cortes de 2, 5 y 15 s igual de rápidos.

## Orden
RED-0 → RED-1 → RED-2 → **prueba en el visor** → RED-3 → RED-4 → **prueba en el visor** → RED-5 → RED-6.
RED-1 es el cambio más pequeño y quita un fallo entero. RED-4 va después de RED-2 porque, sin keyframes
ligeros, la paridad extra llenaría más la cola.

## Riesgos
- Keyframe ligero: se puede ver borroso un instante. Comparar capturas antes de fijar el tamaño.
- El simulador es un modelo: ninguna meta se da por cumplida sin el visor.
- `feat/color-depth-setting` toca `synthetic/mod.rs`, `network/mod.rs`, `main.rs` y el protocolo;
  `feat/pico-headsets`, `network/mod.rs`. Los cambios son pequeños, pero hay que coordinar la integración.

## Fuera del plan
RAM y VRAM, vatios, CPU al límite, cable USB y el tiempo de reconexión tras apagar la Wi-Fi (5,2 s; no investigado).

## Resultados

### RED-1 · Reloj
- Las muestras lentas ya no matan el reloj: el último desfase bueno se conserva y su incertidumbre crece
  50 µs por segundo, hasta que las lentas den uno mejor o demuestren que un reloj ha saltado.
- El límite de incertidumbre para enviar sube de 15 a 100 ms.
- Test `a_network_that_becomes_slower_never_stops_the_video`: 5 minutos con 10, 20 y 40 ms de retraso. Con el código
  de antes se para a los 34 s (4 de red buena y 30 de caducidad), como en el visor. Ahora no se para.

### RED-0 · Simulador
`cargo test -p snail-quest --lib chain_sim_tests::table -- --ignored --nocapture`. Comportamiento de hoy, 72 fps,
170 kB por fotograma, keyframe de 1190 kB, 7 s de medida tras el cambio de red:

| Red | Imágenes/s | Parada más larga | Keyframes |
|---|---|---|---|
| Limpia | 71,9 | 14 ms | 0 |
| 1 % de pérdida | 54,5 | 0,6 s | 22 |
| Ráfagas | 60,4 | 0,3 s | 24 |
| 150 Mbps | 71,9 | 16 ms | 0 |
| 150 Mbps y un fotograma perdido | 11,9 | 5,8 s | 24 |
| 110 Mbps | 26,7 | 4,3 s | 17 |
| 60 Mbps | 1,1 | 6,8 s | 27 |
| 30 Mbps | 0 | 7 s | 28 |

`TELEM` añade `idr=(sent asked held)` y `clock=(unc slow)`. `unc=None` quiere decir que no hay reloj válido.

Pendiente de RED-0, con el visor: la 0.4.1 con `abr=on` y con `SNAILXR_FAST_NACK=1`, y el motivo de cada descarte.

### RED-2 · Keyframes
- **Visor:** espera un keyframe mientras sigan llegando sus trozos (hasta 250 ms en total, o 60 ms de silencio) y
  mientras tanto no pide otro. Antes lo tiraba a los 30-50 ms. Necesita APK.
- **Servidor:** un keyframe se reparte en 4 ms en vez de 2, con el mismo ritmo que un fotograma normal.
- **HEVC:** tope del 250 % solo para keyframes (`SNAILXR_ENC_MAX_KEYFRAME_PCT`; 2000 lo quita). `vq_bench`, 100 Mbps:
  de unos 790 a 317 kB y de 10 a 19 ms de codificación, solo en ese fotograma. Calidad: 31,2 dB, como los de
  alrededor (30,7-31,8). En AV1 el driver casi no hace caso. H.264 se queda sin tope: el resultado no era regular.
- **Corregido tras la primera prueba en el visor (2027-01-01):** el porcentaje solo dejaba 17-24 kB al escritorio a
  4-7 Mbps y el texto no se leía; quieto, tardaba en mejorar porque casi no se mandan imágenes. Ahora el tope no baja
  de 300 kB salvo con el freno actuando. Primer fotograma de un escritorio de texto a 4 Mbps (SSIM): 0,68 → 0,98
  (0.4.1: 0,92).
- **Descartado:** alargar en el servidor el plazo entre keyframes cuando fallan. No ayuda con la red llena y con 1 % de
  pérdida empeoraba. Sigue en 150 ms: quien sabe si el keyframe aún llega es el visor.

Simulador, con la espera y el reparto nuevos en las dos columnas (media de 6 semillas):

| Red | 1190 kB: img/s, parada | 317 kB: img/s, parada |
|---|---|---|
| 1 % de pérdida | 33,7 · 1,2 s | 50,7 · 0,6 s |
| Ráfagas | 59,8 · 0,31 s | 64,9 · 0,17 s |
| 150 Mbps y un fotograma perdido (antes 5,8 s) | 71,7 · 0,10 s | 71,7 · 0,05 s |
| 110 Mbps | 26,7 · 4,3 s | 26,7 · 4,3 s |
| 60 Mbps | 1,1 · 6,8 s | 1,1 · 6,8 s |

La meta de 150 Mbps se cumple en el simulador. La de 110 y 60 no: se envía más de lo que cabe y la cola no se vacía
nunca. Eso es RED-3.

Para más adelante: `recover_from` (E4) evita el keyframe, pero solo existe en AV1 y pide un cambio de protocolo.

### RED-3 · Freno de emergencia
Solo servidor (`link_brake.rs`), con `abr` encendido o apagado. `SNAILXR_LINK_BRAKE=off` lo quita.
- **Medida:** antigüedad del paquete más viejo enviado que el visor aún no ha visto, menos el mínimo de los últimos
  10 s. Sale de `VideoFeedback` (cada 200 ms), sin cambiar el protocolo ni esperar fotogramas completos.
- **Frena** con más de 45 ms de cola en dos avisos, o 90 en uno: baja a la mitad de lo que llega hasta vaciarla, sigue
  al 85 % y sube poco a poco. Si vuelve a chocar, espera el doble antes de tantear (2 a 30 s). Mínimo, 5 Mbps.
- **No frena** por pérdida sin cola ni por lejanía: si al bajar el retraso sigue igual, es que el camino es más largo.
- El límite cuenta vídeo sin paridad ni cabeceras, con la proporción real de cada momento. Tu bitrate no cambia: el
  freno solo limita al codificador por debajo.
- `TELEM` añade `queue=` y `brake=`; el registro dice `LINK brake on/off`.

**Fallo encontrado en el codificador:** en HEVC, al cambiar el bitrate el driver (iHD) reinicia su control y el primer
fotograma pesaba 1120 kB con un presupuesto de 83. Además solo lee el tope de tamaño en ese momento, así que el de los
keyframes se perdía. Ahora todos los fotogramas llevan el tope: 87 kB. También pasaba con el reparto por fotograma
cuando cambian los fps del juego. Ese fotograma tarda unos 7 ms más en codificarse.

Simulador, 17 s tras el cambio, media de 3 semillas, con el exceso medido del codificador (hasta 50 % tras un cambio):

| Red | Sin freno: img/s, parada | Con freno: img/s, parada |
|---|---|---|
| 110 Mbps | 11,9 · 14 s | 72,0 · 0,02 s |
| 90 Mbps | 1,6 · 16 s | 71,4 · 0,12 s |
| 60 Mbps | 0,5 · 17 s | 70,3 · 0,40 s |
| 30 Mbps | 0 · 17 s | 69,7 · 0,65 s |
| 10 Mbps | 0 · 17 s | 68,6 · 0,91 s |
| 40 Mbps, 2 s de cada 5 | 37,6 · 2,1 s | 66,3 · 0,65 s |
| Limpia, con pérdida o lejos | | igual, el freno no salta |

**Cambios sobre el plan:**
- El suelo del bitrate automático se queda en un cuarto del pedido. También baja por pérdida suelta, y con 8 Mbps de
  suelo una red con ruido acabaría en muy mala calidad sin motivo. Por debajo ya actúa el freno.
- Solo VA-API (Intel y AMD). NVENC y Vulkan Video no tienen un bitrate de control aparte: ahí mide y avisa, no limita.

**Queda por ver en el visor:** la red del simulador es un modelo con 120 ms de cola, no una grabación.

**Ajustado tras la prueba en el visor (2027-01-01):** con 20 Mbps durante 30 s hubo 4 congelamientos grandes y 90
fotogramas perdidos, y el freno tardó 17 s en soltar. El perfil `prueba-20` del simulador repite las cuatro rachas.
- El límite cuenta paquetes, no vídeo: la paridad subía tras cada choque y volvía a llenar la red.
- Lo que tira una cola llena ya no sube la paridad (`FecPolicy::skip`).
- Tras vaciar la cola sigue al 70 % y sube de 6 en 6 %, cada 600 ms. Por encima de lo conocido, a la primera señal de
  cola (30 ms) vuelve atrás. Espera entre tanteos: 4 a 30 s.
- Diez avisos seguidos sin pillar un fotograma a medias: la red vuelve a ser ancha y sube un 15 % por aviso. Si recae
  en menos de 30 s, la próxima vez pide el doble de avisos.

| Simulador, 33 img/s y 31 Mbps, 5 semillas | Antes | Ahora |
|---|---|---|
| Paradas de más de 0,1 s | 6-7 | 3-4 (una de 0,64 s al caer la red; las demás, 0,14 s) |
| Hasta soltar el freno | 10-11 s | 3,4 s |

A cambio, mientras tantea menos, el vídeo usa algo menos de la red estrecha (ancho de 60 Mbps: 45 en vez de 48).
En `va-y-viene` salen 67,3 img/s y 6 keyframes, en vez de 68,0 y 5.

**Visor, una pasada con cada uno, 30 s a 20 Mbps:** de 90 fotogramas perdidos en 4 rachas a 27 (25 en el primer
segundo y dos sueltos); el freno suelta 3 s después de volver la red, antes 17. Con 1, 2 y 5 % de pérdida: 0, 1 y 1.

### RED-4 · Paridad y reenvío
- **Paridad Reed-Solomon** (`fec_rs`, `REED_SOLOMON_VIDEO_FEC`): bloques intercalados de unos 64 trozos; cada trozo de
  paridad sustituye a cualquiera de su bloque. Encendida si las dos partes la conocen; `SNAILXR_REED_SOLOMON=0` la quita
  para comparar. Con pérdida, la cantidad se calcula para que falle uno de cada 10 000 fotogramas, no más de un 30 %.
- **Reenvío con mapa de bits** (`VideoNackMap`, `FAST_NACK_V2`): pide solo lo que la paridad no cubre, hasta un cuarto del
  fotograma, y una segunda vez si queda tiempo. **Apagado de fábrica** (`SNAILXR_FAST_NACK=1`) hasta la prueba en el visor.
- **Sin biblioteca, al contrario de lo previsto.** Medido en el Quest 3S, reparar 3 trozos de 130:
  `reed-solomon-simd` 3.1 0,94 ms (pasa del límite), `reed-solomon-erasure` 6.0 0,29 ms y arrastra más de diez
  dependencias, propio 0,23 ms. A cambio, los tests prueban todas las formas de perder 3 de 10 trozos, 200
  combinaciones al azar en bloques grandes y bytes fijos calculados aparte con la definición.
- **Coste:** en el Quest, reparar 2 de 65 trozos 0,12 ms, 3 de 130 0,23, 6 de 240 0,49 y 24 de 240 1,1 (un 10 % de pérdida en
  un fotograma de 320 kB, lo único que pasa de 0,5 ms). Solo se gasta en los fotogramas que pierden algo. En el PC,
  crear la paridad de 130 trozos cuesta 0,19 ms, repartidos durante el envío.
- `main` se ha unido a la rama: el v0.32 ya estaba usado.

Simulador, 72 fps, 170 kB por fotograma, media de 3 semillas:

| Red | XOR: img/s, parada | Reed-Solomon | Con reenvío |
|---|---|---|---|
| 1 % de pérdida | 52,1 · 0,64 s | 71,8 · 34 ms | 72,0 · 15 ms |
| 2 % | 23,5 · 0,88 s | 71,9 · 38 ms | 72,0 · 15 ms |
| 5 % | 1,7 · 2,8 s | 72,0 · 14 ms | 72,0 · 14 ms |
| Ráfagas | 63,2 · 0,29 s | 64,5 · 0,14 s | 71,6 · 44 ms |
| Lejos del router | 35,3 · 0,65 s | 65,3 · 0,15 s | 71,5 · 63 ms |

Limpia, estrecha, con retraso o con cortes: igual que antes. Con un 5 % de pérdida se envía un 11 % más que en una red
limpia (115 frente a 103 Mbps); con XOR eran 126, por los keyframes. Las metas se cumplen **en el simulador**; falta el visor.

### Audio · dos envíos con pérdidas (fuera del plan)
En la prueba del visor con 1-5 % de pérdida el sonido se oía borroso: cada paquete (5 ms) iba una sola vez y el visor
solo puede tapar el hueco. Ahora, con un 0,3 % o más de pérdida en los últimos 5 s, el servidor manda cada paquete otra
vez junto al siguiente (`audio_repeat.rs`). El visor ya descarta los repetidos: sin cambio de protocolo, de APK ni de
retraso. Son unos 1,6 Mbps más; con la red llena no hay copias. `SNAILXR_AUDIO_REPEAT=off` lo quita. `TELEM` añade
`lost=` y `audio_copies=`.

| Pérdida | Huecos por minuto, antes | Con copias |
|---|---|---|
| 1 % | 104 | 1 |
| 2 % | 223 | 2 |
| 5 % | 587 | 30 |

Medido con el búfer real del visor y pérdidas sueltas. Una ráfaga que se lleve los dos envíos sigue dejando hueco. El
micrófono sigue igual: necesita cambiar la APK.

### Imágenes completas que caben (tras la prueba de las 22:21 en el visor)
AV1, 31 Mbps, juego a 24 img/s. Con 20 Mbps: 31 imágenes completas pedidas en 30 s, 3 congelamientos fuertes. El tope de
RED-2 solo existía en HEVC: la primera imagen completa tras frenar pesó 542 kB y en la cola de esa red caben unos
250 kB, así que se perdía y el visor pedía otra. Además, en AV1 los fotogramas tardaban casi 1 s en encoger. Y en HEVC
el suelo de 300 kB seguía puesto con el freno si el juego iba lento.

Ahora el freno avisa al codificador (`set_narrow`): en AV1 pone un tope del 120 % y en HEVC quita el suelo. Al soltar el
freno se levanta: los tamaños vuelven a ser los de antes. `vq_bench`, Arc A750, AV1 a 45 kB por fotograma (kB):

| | 4 primeros fotogramas | 1.ª imagen completa | 2.ª |
|---|---|---|---|
| Antes | 147, 127, 125, 119 | 405 | 177 |
| Ahora | 90, 71, 57, 51 | 169 | 133 |

Simulador, 5 semillas: la parada más larga pasa de 1,64 a 0,87 s y las imágenes completas de 21 a unas 15. Hay más
paradas cortas (8 en vez de 5). En el visor está sin probar. Durante el atasco se verá más borroso.
- **Probado y descartado:** callar el vídeo hasta vaciar la cola antes de la imagen completa (no mejora); en AV1 el
  driver ignora los límites de QP y el tamaño del búfer (HRD).

**Prueba en el visor (red4d, 22:57, misma prueba, ventana del escritorio cerrada):** con 20 Mbps, 3 imágenes completas
pedidas (antes 31), 17 imágenes perdidas en los primeros 2 s y 1 más después, juego a ~37 img/s. El usuario vio 2
congelamientos leves, la imagen no se quebró y el audio llegó limpio. El vídeo usó 6-13 de los 20 Mbps.

### La ventana del escritorio, bajo el freno
Su vídeo (1080p AV1, 8 Mbps) iba siempre a tasa fija. Con `vq_bench` y un clip de texto y vídeo, una imagen completa pesa
287-366 kB, y se manda una cada vez que se abre la ventana: más que la cola de una red de 20 Mbps. El tope del codificador
apenas la reduce (53-210 kB, muy variable).

Ahora, mientras el freno está puesto: 24 img/s como mucho, una quinta parte de lo que pueden usar los ojos, y cada imagen
completa repartida en 200 ms (el visor espera hasta 250 ms si siguen llegando sus paquetes). No se codifica otra hasta que
sale la anterior, y pedir otra mientras tanto no hace nada. Sin freno, todo igual que antes. No cambia el protocolo ni
la APK.

Simulador (abrir la ventana dos veces con la red llena): parada más larga de 14-16 s antes, 0,87 s ahora, lo mismo que con
la ventana cerrada. El modelo exagera (un vídeo siempre en marcha en la ventana); en el visor la parada fue de unos 5 s.
Falta probarlo en el visor.

**Prueba en el visor (red4e, 23:17):** al abrir la ventana, 7 imágenes completas pedidas y después ninguna en 24 s con la
ventana abierta. El usuario vio 2 congelamientos en total y la ventana bien.

### RED-5: recuperarse sin imagen completa (hecho, sin probar en el visor)
Protocolo `v0.34`, `FRAME_RECOVERY_V1`, solo AV1. El visor pide ayuda diciendo cuál fue la última imagen buena y conserva su
decodificador en vez de vaciarlo. El PC contesta con dos imágenes seguidas que parten de esa: basta con que llegue una. Si
la pérdida tiene más de ocho imágenes, o el decodificador perdió las suyas, imagen completa como siempre. El visor vuelve
a pedir a los 80 ms (antes 250). Con el freno puesto tampoco se mandan las imágenes completas periódicas (cada 240).
Una pérdida dentro del propio PC y la ventana del escritorio siguen usando imágenes completas.

Simulador, 4 semillas, `recovery_table`:

| | Parada más larga, antes → ahora | Imágenes completas |
|---|---|---|
| Atasco a 20 Mbps, juego a 24 img/s | 874 → 553 ms | 15-19 → 2 |
| Atasco a 20 Mbps, juego a 38 img/s | 647 → 573 ms | 11-12 → 6 |
| Ráfagas | 57 ms (una semilla 293) → 126 ms (una semilla 56) | 15-20 → 2-3 |
| Pérdida del 5 % | 16-43 → 16 ms | 2-3 → 2 |
| Lejos del router | 62-63 → 58-62 ms (una semilla 143) | 12-18 → 2-3 |

- A 24 img/s hay más paradas cortas (8-13 en vez de 6-8), aunque se muestran algo más de imágenes por segundo.
- En ráfagas las paradas suelen ser más largas: la respuesta ligera también se pierde a veces y hay que volver a pedirla.
- Probado: una sola imagen de respuesta para más, y tres ocupan demasiado. La respuesta necesita la misma paciencia que una
  imagen completa al llegar; sin ella salía peor que antes (1,35 s).
- `SNAILXR_RECOVERY=0` lo apaga, para comparar. En la línea de la red, `recovered=` cuenta las imágenes de respuesta.

**Primera prueba en el visor (red5, 00:10 del 2 de enero): no llegó a actuar.** 24 peticiones y `recovered=0`. El control de
salida del PC (`admit_with_expected_codec`) no conocía las imágenes de recuperación, las tiraba y pedía una completa. El
simulador no pasa por ahí. El usuario vio 1 congelamiento fuerte, que también paró la ventana del monitor.

Corregido (red5b, solo cambia el servidor). `headset-sim` ya negocia la recuperación. Con el servidor y el codificador reales,
AV1, 8 % de pérdidas y 11 s: 24-26 imágenes de recuperación y 2-3 completas (antes 0 y 38). Lo recibido se decodifica entero
con dav1d, sin errores.

**Segunda prueba en el visor (red5b, 00:19):** la recuperación ya actúa. Con un 5 % de pérdidas, 2 fallos arreglados sin
imagen completa. Con 20 Mbps y la ventana del monitor abierta, 75 imágenes perdidas en 6 s, 33 peticiones y 13 completas. El
usuario vio 2 congelamientos leves, audio limpio y, en el primero, un color raro. Causa del color sin confirmar: el vídeo que
sale del PC es correcto (`headset-sim --lose-every 17`, 284 de 284 imágenes idénticas a las del vídeo sin pérdidas, 20 de
ellas de recuperación).

red5c (servidor y APK):
- Al destaparse la red llegan varias imágenes juntas y una pisaba a la que esperaba al decodificador; eso lo vaciaba y pedía
  una completa. Ahora se queda la que esperaba, salvo que la nueva no la necesite. El simulador no modela este paso.
- Si la respuesta es una imagen completa, no se manda otra antes de 250 ms: el visor pregunta cada 80.
- `LINK loss:` en el registro del servidor dice por qué se respondió con cada tipo.

**Tercera prueba en el visor (red5c, 00:39), con la ventana del monitor abierta:** el usuario vio 1 congelamiento leve, sin
imagen quebrada ni colores raros, audio limpio y la ventana normal. Con 1, 2 y 5 % de pérdidas no se descartó ninguna imagen.
Con 20 Mbps, 14 imágenes perdidas (75 en red5b), todas en el primer segundo, 7 peticiones y 2 completas; la parada duró unos
0,8 s (calculado por los números de imagen). Es una sola pasada. Queda: las primeras imágenes de recuperación no llegan con
la red ya atascada, y el freno se queda en 9-13 Mbps de los 20 disponibles. El color raro de red5b no volvió; causa sin
confirmar.
