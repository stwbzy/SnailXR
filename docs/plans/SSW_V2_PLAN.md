# SSW v2: menos anomalías en la imagen

2026-12-22 · Base revisada: `main` @ `f80702b`. **V0 y V1 hechas (V1 instalada); V2
conectada de punta a punta, falta probarla en el visor (rama `feat/ssw-v2`).** Resultados al final.
Recoge lo que quedó sin hacer de `SSW_STATIC_WORLD_PLAN.md` (rama `origin/feat/ssw-lab-parallax`)
y añade la autocomprobación, el relleno con el otro ojo y las manos con la pose del mando.

## Qué enseña ASW

| Sistema | Qué hace | Qué tomamos |
|---|---|---|
| ASW 1.0 | Solo color. Meta admite fallos en huecos, luces que cambian y patrones repetidos | Es donde está hoy nuestro SSW |
| ASW 2.0 | Corrige la traslación de la cabeza con la profundidad del juego; ASW queda para el resto | La separación cabeza / objetos, con profundidad **estéreo propia** (ADR-0011 prohíbe la del juego) |
| SSW de Qualcomm | Quita la pose antes de estimar, filtra sin perder bordes de manos, corrige patrones repetidos | Detectar los vectores dudosos (V1) |
| AppSW | Un píxel solo puede moverse en una dirección; la UI va en otra capa | Límite conocido: transparencias |
| GFFE (Intel/UCSB, 2024) | Rellena huecos con un fondo acumulado; gana la profundidad menor | Fondo acumulado, sin su red neuronal |

## Causas en nuestro código

1. `SswFrame` lleva `orientation` y no `position`: la traslación de la cabeza se trata como
   objetos en movimiento. En el laboratorio, un mundo quieto sale con 1,78 px de error y
   1,21 de parpadeo (`room-sway`; ATW: 0,47 y 0,03).
2. Presupuesto fijo de 2000 kbps: 6,9 KB por campo a 36 fps. Con el stick, el campo sintético
   ocupa unos 26 KB, así que se descarta y SSW se apaga.
3. El vector cero no tiene ventaja: el grano de la imagen mueve paredes quietas (0,42 px).
4. Muestreo bilineal: el texto sintético pierde un 23–36 % de detalle al trasladar la cabeza.
5. La malla es continua: en el borde de un objeto estira el fondo.
6. Orden por `−|mv|`: lo más rápido va delante, aunque esté detrás.

Las cifras de 1 a 4 son de escenas sintéticas; falta confirmarlas con VRChat.

## Fases

### V0 — Medir con VRChat real
Portar a `main` el laboratorio con paralaje (`ada00b7`) y grabar tres tomas de 10 s: menú
moviendo la cabeza, giro ante marcos y columnas, y stick. A 72 fps, con SSW y Auto-DRS apagados.

### V1 — Arreglos sobre el SSW actual
- **Presupuesto que nunca apaga el campo:** proporcional al bitrate del vídeo. Si no cabe:
  bloque de 32 px, luego quitar los vectores menos fiables, nunca el campo entero.
- **Preferencia por quieto:** un vector distinto de cero debe ganar al cero por más que el ruido
  medido de la imagen.
- **Autocomprobación por bloque:** al llegar el frame real N, el PC predice N desde N−1 con el
  campo anterior y compara el error con el de no mover nada. Si mover fue peor, ese bloque reduce
  su vector en el siguiente campo, con histéresis y transición suave entre vecinos. Cubre
  partículas, luces, patrones repetidos y rebotes sin un detector para cada uno.
  Límite: reacciona un frame tarde.
- **Filtro nítido** (Catmull-Rom) en la síntesis. Único punto de V1 que necesita APK.
- *Puerta:* `room-still` < 0,1 px; `room-stick` siempre sintetiza; detalle del texto > 90 %;
  ninguna escena pierde más de 0,3 dB.

### V2 — Profundidad estéreo + pose real (el cambio grande)
- PC: profundidad por bloque a partir de los dos ojos, ajustada a planos (las rectas siguen
  rectas). 3DRS solo sobre lo que la cabeza no explica.
- Visor: el mundo quieto se mueve con la **pose real** del refresco, no con una extrapolación.
- Campo v2 en el protocolo; v1 se conserva y se cambia en vivo para comparar.
- Primero **solo la cabeza**. Con el stick se mantiene 3DRS.
- *Puerta:* error ≤ 0,25 px y parpadeo ≤ 0,15 en `room-sway/bob/neck-yaw`; ≤ 1 ms extra en la
  A750; ≤ 15 % más en el pase del visor.
- Dato previo: el prototipo de CPU bajó la ondulación y el parpadeo entre 8 y 38 veces.

### V3 — Bordes y huecos (necesita V2)
- Cortar la malla en los saltos de profundidad y ordenar por profundidad real.
- Rellenar el hueco en este orden:
  1. **El otro ojo**, que ya está en la misma imagen y ve el fondo por un lado del objeto.
     Mano a 0,5 m y fondo a 3 m: franja de unos 85 px (con ~800 px por unidad de tangente).
     Avatar a 2 m y fondo a 5 m: unos 15 px.
  2. **Fondo acumulado** de frames anteriores, a ¼ de resolución.
  3. Estirar solo el fondo, nunca el objeto.
- El otro ojo solo cubre un lado, y no sirve para movimiento vertical.
- *Puerta:* `room-hand`, error de borde de 2,22 a < 1 px; coste medido en el Quest.

### V4 — Manos con la pose del mando
- El visor conoce el mando en cada refresco. Los bloques de la mano y el láser siguen ese
  movimiento real en vez de una línea recta.
- Solo donde el movimiento del mando explique el medido entre N−1 y N. Si el avatar no lo sigue
  (IK, animaciones, gestos), se queda el vector normal.
- *Puerta:* mano que frena o gira en seco, error a la mitad que con V3.

### V5 — Cámara del stick
- Un movimiento rígido de 6 números para todo el mundo. Es lo más incierto: en el prototipo
  bajó el error de 3,14 a 1,40 px, pero el parpadeo subió de 1,38 a 1,52.
- Solo entra si gana en error **y** parpadeo.

## Orden

V0 → V1 → prueba en el visor → V2 → prueba → V3 → V4 → V5.

## Resultados de V1 (2026-12-22, laboratorio sintético)

Antes = estimador anterior con 2000 kbps. Ahora = los mismos 2000 kbps, 24 frames.

| Escena | dB sobre ATW | error (px) | flicker (px) | detalle del texto |
|---|---|---|---|---|
| `room-still` | −2,35 → 0,00 | 0,42 → 0,00 | 0,53 → 0,00 | 100 % |
| `room-sway` | +1,54 → +3,18 | 1,78 → 0,72 | 1,21 → 0,48 | 64 → 75 % |
| `room-bob` | +2,02 → +2,84 | 0,77 → 0,26 | 0,67 → 0,16 | 77 → 88 % |
| `room-neck-yaw` | +1,36 → +2,03 | 1,35 → 0,62 | 1,25 → 0,50 | 65 → 77 % |
| `room-hand` | +1,23 → +2,34 | 1,84 → 0,84 | 1,27 → 0,59 | 64 → 76 % |
| `room-stick` | no sintetizaba → +7,50 | 6,76 → 4,43 | – | 79 % |
| `room-smooth-turn` | no sintetizaba → +7,07 | 19,98 → 6,26 | – | 82 % |

Las escenas planas que ya existían quedan a ±0,2 dB de como estaban.

Qué se hizo:
- **Prueba de movimiento por bloque y eje** (`settle.rs`, en CPU, tras la GPU): un vector debe ganar
  a quedarse quieto por más que el grano. Una línea horizontal no mide movimiento horizontal. Lo que
  no prueba nada copia a sus vecinos. ~0,4 ms por ojo en el peor caso medido.
- **Vector corto en caso de empate** (no estaba en el plan; es lo que más bajó el error): junto a una
  línea inclinada muchos vectores encajan igual. Se desactiva solo cuando toda la vista va rápida.
- **Presupuesto**: un octavo del vídeo, con el ajuste 16 como mínimo y tope de 10 Mbps. Si no cabe:
  32 px y luego menos precisión; el campo ya no se tira.
- **Catmull-Rom** en los frames sintéticos, solo si la imagen va 1:1 y sin foveación: con escala, el
  frame real también es bilineal y la nitidez saltaría de uno a otro.

Puertas: `room-still` ✓, stick ✓, ninguna escena pierde > 0,3 dB ✓, **texto > 90 % ✗**. A la
resolución real del visor (1280×1440 por ojo) el texto al andar pasa de 71 a 86 %.

**Autocomprobación: descartada.** Tres criterios medidos. Dos no cambian nada (tampoco en `pulse`,
la escena hecha para ella) y el tercero resta 1,1 dB al stick y 1,9 al giro. Un patrón periódico que
se desliza falla igual en todos los frames, así que no se puede detectar así.

Pendiente de medir: coste en la A750 con la GPU libre (con el juego abierto la diferencia no se
distingue del ruido) y coste del filtro en el visor (9 lecturas en vez de 1).

Idea abierta: con el stick, los bloques de 32 px rinden mejor que los de 16 (+7,5 frente a +6,3 dB),
pero empeoran las manos (error 0,91 → 2,01 px).

## Resultados de V2, primera parte (2026-12-22, laboratorio sintético, CPU)

`depth.rs`: profundidad por bloque con los dos ojos y el frame anterior. El frame anterior se
recoloca con esa profundidad y la pose de la cabeza, 3DRS mide solo lo que sobra, y la malla suma
la paralaje de la pose real de cada refresco. Se activa en el laboratorio con `--depth`; **el servidor
y el visor aún no la usan**.

V1 → V2, 24 frames, píxeles codificados:

| Escena | dB sobre ATW | error | flicker |
|---|---|---|---|
| `room-sway` | +3,18 → +4,04 | 0,72 → 0,10 | 0,48 → 0,13 |
| `room-bob` | +2,84 → +3,30 | 0,26 → 0,07 | 0,16 → 0,05 |
| `room-neck-yaw` | +2,03 → +2,35 | 0,62 → 0,06 | 0,50 → 0,05 |
| `room-hand` | +2,34 → +4,02 | 0,84 → 0,43 | 0,59 → 0,40 |
| `room-stick` | +7,50 → +7,45 | 4,43 → 4,42 | 1,50 → 1,52 |
| `room-smooth-turn` | +7,07 → +7,12 | 6,26 → 6,25 | 5,11 → 5,10 |

Con el juego a 24 fps (`every:3`), que es donde más se nota: `room-sway` 0,85 → 0,08 px y
`room-neck-yaw` 0,86 → 0,09.

Puertas: error ≤ 0,25 y parpadeo ≤ 0,15 en las tres escenas ✓. Coste en la A750 y en el visor: **sin
medir**, no hay versión de GPU.

Lo que se aprendió:
- Lo que cae fuera del otro ojo debe costar la media del bloque. Con un coste fijo ganaban
  profundidades absurdas en los bordes y sobre el texto.
- El texto pequeño nunca encaja del todo entre los ojos: el coste se divide por el contraste.
- Un dibujo que se repite aún puede saltar un periodo (una columna, un frame de `room-sway`). Un
  margen proporcional a la textura lo reduce; se retira cuando se mueve toda la vista.
- Con 32 niveles de profundidad en vez de 48 el error pasa de 0,057 a 0,070 px; con 24, a 0,113.
- En `room-hand` el p95 es 0,12 px: lo que queda son paredes arrastradas por las esquinas que
  comparten con la mano. Es V3.

### Con grabaciones reales de VRChat (2026-12-22)

Tres tomas (menú con la cabeza de lado a lado, giro de 150° y stick), 10 trozos de 32 frames,
`--cadence half`. dB de SSW sobre ATW, media / p5:

| Trozo | V1 | V2 como arriba | V2 final |
|---|---|---|---|
| menú 100 | +0,92 / +0,32 | +1,27 / +0,41 | +1,22 / +0,42 |
| menú 400 | +0,62 / +0,10 | +0,96 / +0,70 | +0,96 / +0,71 |
| menú 600 | +2,64 / +1,72 | +3,40 / +1,92 | +3,43 / +1,93 |
| giro 60 | +2,24 / +0,20 | +2,49 / +0,19 | +2,47 / +0,19 |
| giro 220 | +1,35 / −0,46 | +1,14 / −0,44 | +1,15 / −0,60 |
| giro 380 | +1,97 / +0,50 | +2,54 / +0,60 | +2,44 / +0,62 |
| stick 60 | +1,27 / −0,25 | +1,63 / −0,38 | +1,60 / −0,38 |
| stick 170 | +1,07 / −0,35 | +0,87 / −1,68 | +1,48 / +0,13 |
| stick 300 | +0,48 / −0,74 | +0,60 / −0,49 | +0,72 / −0,41 |
| stick 420 | −0,22 / −0,80 | +0,02 / −0,20 | +0,03 / −0,25 |
| **media** | **+1,23** | **+1,49** | **+1,55** |

- **Ojos e IPD: confirmados.** La profundidad sacada solo de los dos ojos y la sacada solo del
  movimiento de la cabeza tienen la misma escala (moda de la razón: 1,02, 1,00, 1,00 y 0,98).
- **El cuerpo del jugador va con la cabeza.** Darle la paralaje de una pared hacía temblar brazos y
  ropa cuando la cabeza cambiaba de velocidad (stick 170). `attach_to_head`: si el movimiento propio
  de un bloque solo deshace la paralaje, no lleva paralaje. El campo v2 necesita **un bit más por
  bloque**. Coste en las escenas sintéticas: `room-sway` 0,10 → 0,12 px, `room-neck-yaw` 0,06 → 0,07.
- En giro 220 la nota baja por la ropa blanca pegada al borde inferior. En los dos frames mirados a
  ojo, el otro avatar y la habitación tienen menos error que con V1.
- El juego no va a ritmo fijo: entre frames hay de 14 a 55 ms. Cuando la cámara del stick frena de
  golpe, extrapolar se pasa. Eso es V5, y stick 300 y 420 son las tomas para medirlo.
- Arreglado: con el campo reducido a 32 px, la malla leía la profundidad con la rejilla de 16.

### Versión de GPU (2026-12-22)

`ssw_depth.comp` y `snail-gpu/src/depth.rs`, dentro de la misma entrega que el estimador de movimiento
(`GpuMotionEstimator::enable_depth`). El servidor aún no la enciende. Sin posición de la cabeza el
resultado es el de V1.

La agregación semiglobal no hizo falta cambiarla: cada línea es secuencial, pero todas las líneas de
las ocho direcciones van a la vez. Lo que se abarató, midiendo cada cambio:

| Cambio | Efecto |
|---|---|
| Buscar y refinar con las imágenes a la mitad | refinado de 1,0–2,5 a 0,5 ms |
| 32 niveles en vez de 48 (con el anterior) | media de +1,55 a +1,51 dB en CPU |
| Comparar un píxel de cada dos, 3 pasos de refinado, 2 rondas de planos con alcance 3 | sin cambio en las notas |
| Un pipeline por etapa en vez de uno con ocho modos | de 1,13 a 0,78 ms |

Tiempo mínimo por etapa en la A750, **con VRChat abierto**, 1280×1440 por ojo: imágenes 0,07 · costes 0,24 ·
caminos 0,25 · refinado 0,08 · planos 0,13 · esquinas 0,01 = **0,78 ms**. Falta sumar recolocar el frame
anterior una segunda vez, unos 0,1 ms (lo que cuesta la primera). Puerta de ≤ 1 ms ✓, justa y con
mínimos: con el juego compitiendo la GPU se reparte y la mediana del estimador entero, V1 o V2, sube
a 9–20 ms. **Falta medir sin juego y dentro del servidor.**

Calidad con la GPU en los mismos diez trozos: **+1,52 dB** de media (V1 +1,23; CPU +1,55), mejor que V1
en 9 de 10. El peor fotograma de stick 170 empeora de −0,35 (V1) a −0,77. Sintéticas: `room-sway`
0,11 px y 0,13 de parpadeo, `room-bob` 0,08 y 0,05, `room-neck-yaw` 0,09 y 0,09, `room-hand` 0,44,
`room-stick` 4,52. GPU y CPU dan la misma profundidad (máximo 0,005 1/m en el test) y los mismos vectores.

Probado y descartado: cuatro direcciones en vez de ocho (caminos de 0,36 a 0,17 ms antes de separar los pipelines, pero
`room-sway` sube a 0,15 de parpadeo, el límite) y un pipeline por etapa también en
`ssw_motion.comp` (2,71 frente a 2,56 ms: más lento).

La semilla de HSAA no se usa con profundidad: trae el movimiento entero, no lo que sobra.

### Protocolo, servidor y visor (2026-12-23)

**Conectado de punta a punta; sin instalar ni probar en el visor.** Formato en RFC-0007 §2.3 (v0.28,
`SSW_DEPTH_V1`). El servidor lo usa si el visor lo admite; `ssw-depth on|off` cambia entre V2 y V1 en
vivo y no se guarda.

Precisión de la profundidad, media en los diez trozos (dB sobre ATW, GPU, 10 Mbps de presupuesto):

| Envío | dB | Bytes |
|---|---|---|
| 10 bits, bloques de 16 px | +1,563 | – |
| 8 / 7 / 6 bits, 16 px | +1,561 / +1,564 / +1,562 | 7 bits: ~7 000 |
| 8 / 7 bits, 32 px | +1,566 / +1,566 | 3 083 / **2 354** |

Se envían 7 bits en bloques de 32 px. En las escenas sintéticas la nota cambia menos de 0,03 dB.

Con los bytes reales y el mismo presupuesto para las dos versiones:

| Presupuesto | V1 | V2 |
|---|---|---|
| 10 Mbps | +1,326 | **+1,564** |
| 4 Mbps | +1,302 | **+1,536** |

- **El campo V2 ocupa menos que el de V1** cuando solo se mueve la cabeza (6,7–8,3 KB frente a
  9–12,6 KB de mediana): los vectores quedan casi todos a cero. Con el stick ocupan parecido
  (24–36 KB, V1 24–32).
- Peor caso: stick 170 a 4 Mbps, p5 −0,80 (V1 −0,42).
- Tiempo de la profundidad sin juego: 0,51 ms de mínimo y 1,1 de mediana (GPU en reposo, sin subir de
  frecuencia); el estimador de movimiento, 2,1 de mínimo.
- La malla del visor coincide con la referencia de CPU (diferencia media 0,03 niveles, ≤ 1 píxel > 8) y
  con foveación da la paralaje exacta (peor píxel 0,5 niveles). En la A750 no añade tiempo medible.

La traslación se mide desde el primer refresco que mostró el frame, no desde la pose con la que se
dibujó. El laboratorio usa poses exactas, así que esto **solo se puede comprobar en el visor**.

**Probado en el visor (2026-12-23, VRChat, 72 Hz, `locked_half`, a ciegas):** el mundo se ve bien y no
tiembla; a simple vista no se distingue de V1 en esa escena. El pase del visor cuesta lo mismo
(3,40 ms de app frente a 3,34, GPU 33 % en ambos) y el PC 0,5 ms más. Las manos rápidas se deforman en
las dos versiones (V4). Lo peor es cuando VRChat se retrasa: siguiente apartado.

### V2.1 — Tirones del juego (2026-12-23)

**Causa medida en esa sesión:** con VRChat a unos 17 fps, en 8 s se codificaron 134 frames y se
enviaron 49. El resto llegaba después de su hora de pantalla y se tiraba ya codificado; cada uno pedía
un IDR y reiniciaba la cadena, así que el siguiente iba sin campo. El visor tenía la misma regla en
tres sitios (paquetes, decodificador, presentación).

- Los frames nuevos del juego se envían y se muestran aunque lleguen tarde (300/400 ms de margen,
  RFC-0007 §4.1). `late-frames on|off` lo cambia en vivo en el servidor; `late_sent` y `late_drop` en
  `TELEM` los cuentan.
- Si los vectores no sirven pero hay profundidad, el mundo sigue a la cabeza (`head_only` en el log).
- La paralaje ya no desaparece de golpe a los 500 ms ni a los 30 cm: sigue a la cabeza 10 cm y se
  frena hasta 20. Un salto del tracking (15 cm en un refresco) la anula.
- Los vectores se siguen en línea recta 28 ms como mucho.

Límite de la extrapolación, seis tomas reales con tirones simulados (dB sobre ATW, GPU):

| Límite recto / extra | 1 de cada 4 | 1 de cada 6 | Parón de 6 |
|---|---|---|---|
| un intervalo / 0,5 (antes) | +1,17 | +1,19 | +1,22 |
| **28 ms / 0,5** | **+1,22** | **+1,28** | **+1,24** |
| 14 ms / 0,5 | +1,20 | +1,26 | +1,28 |
| solo la cabeza | +0,95 | +1,10 | +1,26 |

La mejora media es pequeña: lo importante son los frames que antes se tiraban. Falta probarlo en el
visor.

### V4 — Manos con la pose del mando: laboratorio (2026-12-23)

`hands.rs` (CPU). En el laboratorio: `--hands`. La primera versión seguía al
mando solo donde los vectores medidos coincidían con él; con tomas reales casi no servía (+0,1 dB), porque la mano
real del avatar no se deja medir por bloques. La actual:

1. Parte de dónde estaba el mando en los dos frames y busca en la imagen, de grueso a fino, cómo se movió
   **la mano entera** (desplazamiento, giro y estirado).
2. Reparte los bloques: lo que se explica con la mano va con ella, y la piel lisa hace lo que su alrededor
   de brillo parecido.
3. Aprende cómo sigue al mando el brazo de este avatar (`Arm`: punto de giro y alcance).
4. El visor moverá la mano como siga el mando real, desde el primer refresco del frame.

**Tomas reales de VRChat** (4-saludo, 5-frenar, 6-laser; trozos de 44 frames), dB sobre ATW a menos de 20 cm de
los mandos:

| Trozo | 36 fps, V2 → V4 | 24 fps, V2 → V4 |
|---|---|---|
| saludo 6 / 279 | +0,74 → +3,26 / +0,80 → +3,94 | +0,17 → +2,40 / +0,07 → +3,04 (*) |
| frenar 569 / 403 | +0,37 → +3,75 / +0,77 → +5,08 | +0,03 → +2,11 / +0,38 → +3,11 (*) |
| láser (lento) 185 / 55 | +0,68 → +0,95 / +0,94 → +1,26 | — / +0,20 → +0,61 (*) |
| **sin usar al afinar:** saludo 520 / 640 | +0,16 → +3,72 / +2,03 → +4,04 | −0,07 → +2,91 / — |
| **sin usar al afinar:** frenar 460 / 660 | +0,19 → +4,19 / +1,40 → +3,82 | +0,14 → +3,02 / +0,43 → +2,49 |

(*) Medido antes de los últimos ajustes.

Error de la mano en las salas sintéticas (px codificados), V2 → V4:

| Escena | 36 fps | 24 fps |
|---|---|---|
| `room-hand-wave` | 12,2 → 3,3 | 29,9 → 6,8 |
| `room-hand-jerk` | 5,6 → 1,5 | 13,0 → 3,5 |
| `room-hand-fast` | 49 → 22 | 81 → 26 |
| `room-hand-loose` (no sigue al mando), dB | +2,42 → +2,38 | +4,17 → +4,00 |

Lo que enseñaron las tomas:

- La mano del avatar va **un frame (14 ms) por detrás** del mando: con 5 o 21 ms se pierden 0,2–0,7 dB.
- Ni sus vectores ni su **profundidad estéreo** valen: la palma lisa sale hueca y los huecos entre dedos salen
  pegados a la mano. Se usa la profundidad del mando.
- Los vectores tienen un tope de 63 px por intervalo (~1,5 m/s a medio metro): la mano real lo pasa.

Límites:

- Precio: el fondo pegado a la mano se arrastra más (error medio de `wave` 0,86 → 1,23 px, `fast` 1,4 → 4,1).
  Es V3, y las tomas son sobre un fondo oscuro y liso: falta un mundo con textura.
- Aún hay cuadros sueltos con dedos torcidos.
- Aquí la pose del refresco es exacta.

### V4 — En vivo (2026-12-23)

Conectado de punta a punta; falta probarlo en el visor.

- **Más rápido:** de 20–33 ms a ~7 ms por frame en el laboratorio (~1,6 son reducir las imágenes, que en vivo
  hace la GPU en su mayor parte). Dos hilos: un ojo cada uno y luego una mano cada uno.
- Busca en bloques de **32 px** aunque el campo sea de 16: +0,4 dB y la mitad de tiempo.
- **El retraso de la mano se aprende** (`Lag`, 0–56 ms, empieza en 14): prueba qué retraso explica mejor dónde estaba.
  Las tomas dan 14 ms y las salas sintéticas aprenden 0, que es el suyo.
- **Servidor** (`ssw_hands.rs`): la GPU devuelve la imagen a la mitad (`keep_halves`) y un hilo aparte busca las
  manos, empaqueta el campo y lo publica. Si va con retraso, el campo sale sin manos: el vídeo nunca espera.
- **Protocolo v0.29**, `SSW_HANDS_V1` (RFC-0007 §2.4).
- **Visor:** los vectores de las manos se calculan en cada refresco con los mandos reales, medidos y no predichos:
  la mano parte de la pose con la que se dibujó, que al llegar el frame ya pasó. Pasan de 8 a 10 bits en el
  shader (±256 px por intervalo). La GPU coincide con la referencia (0,04–0,12 niveles de diferencia media).
- Consola: `ssw-hands on|off` (encendido por defecto) para comparar; `status` da `with_hands` y `hands_ms`.

Por el mismo camino que el visor (empaquetar y descomprimir), dB sobre ATW cerca de los mandos a 36 fps: saludo 279
+4,05, frenar 403 +4,96, láser 185 +0,90; sin usar al afinar: saludo 520 +3,67, frenar 460 +4,70. A 24 fps: 403
+2,97, saludo 640 +3,24, frenar 660 +2,60.

Si el juego se para, las manos frenan con el resto del campo (`r` ≤ 1,5) y esperan.

## Descartado

- Más suavizado del campo: medido, no reduce el error.
- Interpolar entre dos frames reales: añade al menos un intervalo de latencia.
- Red neuronal: GFFE tarda 6,62 ms a 1080p en una RTX 4070 Ti Super; nuestra GPU ya va llena.
- Vectores del codificador de vídeo, como ASW: Meta midió la mitad de error con flujo óptico.
- APIs de Meta o Qualcomm y profundidad del juego: ADR-0011.

## Lo que seguirá fallando

Espejos, cristales y humo (dos movimientos en un píxel), cambios bruscos de dirección que no
sean de la cabeza o el mando, y juegos por debajo de la mitad de los Hz.

## Fuentes

- https://developers.meta.com/horizon/blog/asynchronous-spacewarp/
- https://developers.meta.com/horizon/blog/developer-guide-to-asw-20/
- https://developers.meta.com/horizon/blog/asw-and-passthrough-with-nvidia-optical-flow/
- https://developers.meta.com/horizon/documentation/unity/os-app-spacewarp/
- https://www.qualcomm.com/developer/blog/2022/09/virtual-boost-vr-rendering-performance-synchronous-space-warp
- https://www.qualcomm.com/developer/blog/2024/03/gpu-motion-estimation-improved-handling-repeating-patterns
- https://arxiv.org/abs/2406.18551
