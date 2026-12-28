# Reflex2 v2: recuperar la respuesta sin volver a las anomalías

2026-12-26 · Base revisada: `main` @ `436e470` (commits `0b438cb`, `7af7f2b`, `d8c1fcd`, `f7908d7`).
**R0, R1 y R2 hechas en `feat/reflex2-v2` (local, sin instalar).** Resultados al final. Siguiente: prueba en el visor.

## Qué cambió entre las dos pruebas

| Pieza | 1ª iteración (`0b438cb`) | 2ª iteración (en `main`) |
|---|---|---|
| Manos hasta la pose actual del mando | Sí, en todos los refrescos | **Apagado** (`live_hand_warp = false`) |
| Manos en frames reales | Sí | **No**; solo en los sintéticos, y solo avanzan un intervalo |
| Alcance de la mano | 0,30 m | 0,22 m, con más motivos para rechazarla |
| Corte por profundidad y relleno (V3) | Sí | **Apagado** (`v3_inpaint = false` fijo); malla continua |
| Traslación 1:1 de la cabeza | Hasta 12 cm | Hasta 8 cm, luego se frena |
| Vectores de movimiento de los objetos (SSW) | Sí | Sí, igual |
| Predicción del giro con el stick | Sí | Sí, con transición suave en los bordes |
| Phase Sync | Sí | Sí, igual |

La predicción de objetos es el campo de movimiento de SSW, anterior a Reflex2. Sigue activa, pero
solo en frames sintéticos: en los reales `ratio = 0`.

## Causas

1. **Manos (causa principal probable).** La 1ª iteración las llevaba a la pose ya medida del
   mando y quitaba casi toda su latencia (`pose_age` mediana 67–80 ms jugando, más el retraso propio
   del avatar). Eso se perdió. El fallo era real: un recorte de 22–30 cm en bloques de 16–32 px
   parte en dos lo que es mayor que la mano, como el Quick Menu.
2. **Phase Sync no se ajusta a la latencia real.**
   - `pipeline_tail_ns()` suma `vk_compose + encode + lan`, pero `lan` se mide desde
     `source_time`, antes de componer y codificar: cuenta esas etapas dos veces. En el registro,
     `lan ≈ cap_enc + 2 ms`.
   - El adelanto topa en 4 refrescos (55,6 ms a 72 Hz). Al ser un número entero de refrescos, el
     despertar cae siempre sobre el VSync, sea cual sea la latencia.
   - Si el juego llega tarde, espera al siguiente punto de la rejilla y pierde fps.
   - Está activo aunque SSW y Reflex2 estén apagados; solo lo apaga `phase-sync off`, que no se guarda.
3. **La cadena del PC es lenta con la GPU cargada** (abajo). Reflex2 tapa esa latencia; no la quita.

### Simulación con el `PhaseSyncPacer` real
Media de 14 fases, jitter ±1,5 ms, 36 ms de envío a decodificado. No es una medida en el visor.

| Trabajo del juego | Ritmo | fps sin → con | Pose → pantalla sin → con |
|---|---|---|---|
| 14 ms | 72 | 69,6 → 46,5 | 56,9 → 55,6 ms |
| 14 ms | 36 | 36,0 → 36,0 | 56,9 → 55,6 ms |
| 22 ms | 36 | 36,0 → 36,0 | 65,0 → 69,4 ms |
| 29 ms | 72 o 36 | 34,5 → 24,7 | 71,9 → 69,4 ms |

### Registro del 2026-12-26 (medianas de ventanas de 10 min)
| | Casi en reposo (9 fps) | Jugando |
|---|---|---|
| fps | 9 | 23–35 |
| Cola hasta componer | 0,2 ms | 4–21 ms |
| Composición Vulkan | 1,3 ms | 5–11 ms |
| Codificar AV1 | 2 ms | 16–20 ms |
| Decodificar (Quest) | 3,9 ms | 4,8 ms |
| `pose_age` | 25 ms | 40–80 ms |

**Límite:** en esta sesión SSW estaba en `off` (0 campos). Estos datos describen la cadena, no Reflex2.
No hay registro de las dos pruebas de Reflex2.

## Fases

### R0 — Medir Reflex2
- Una línea por periodo: frames reales y sintéticos corregidos, con profundidad propia o anterior,
  manos aplicadas o rechazadas (y motivo), stick calibrado, fps y adelanto de Phase Sync.
- Laboratorio: llevar el frame N a la pose de N+2…N+5 y compararlo con el frame real, con las tomas
  `1-menu`, `3-stick`, `4-saludo`, `5-frenar` y `6-laser`. Mide respuesta y anomalías a la vez.
- *Puerta:* reproduce la diferencia entre las dos iteraciones.

### R1 — Arreglar Phase Sync
- Cola = `ipc_queue + (lan − red de ida ya incluida una sola vez) + reasm + dec + ahb`, sin sumar
  composición ni encode aparte.
- Tope por tiempo, sin redondear a refrescos; la fase usa el adelanto real.
- Regla fija: nunca esperar si eso baja los fps. Si el juego no llega al ritmo, no alinear.
- Interruptor guardado, y apagado por defecto hasta pasar la puerta.
- *Puerta:* en simulación, ≤ 1 % de fps perdidos con 10–35 ms de trabajo y latencia nunca mayor
  que sin él; después, A/B en el visor.

### R2 — Manos en vivo sin partir menús (lo que más se nota)
- **Objeto entero:** crecer desde el mando por movimiento común, no por una esfera de 22 cm. El
  menú pegado a la mano se mueve completo o no se mueve.
- **Caída suave** de la corrección hacia el brazo y el borde, en lugar de un corte.
- **Misma corrección en reales y sintéticos**, para que la mano no oscile entre refrescos.
- **Fuerza según confianza:** 0–100 %, con entrada y salida graduales. Menús quietos siguen
  protegidos por los anclajes de la 2ª iteración.
- Ajuste en vivo `ssw-reflex2-hands 0..100`: probar 0, 50 y 100 en la misma sesión.
- *Puerta:* en `4-saludo` y `5-frenar`, al menos la mitad del error de posición de la mano que hoy;
  en `1-menu`, ningún bloque de menú movido.

### R3 — Bordes y huecos solo donde hacen falta
- Recuperar el relleno de V3 únicamente alrededor de las manos, con máscara más fina que el bloque.
  El corte global con profundidad de 16–64 px sigue apagado: producía los cuadros.
- *Puerta:* sin escalones en objetos cercanos; ≤ 1 ms extra de GPU en el Quest.

### R4 — Quitar latencia de verdad en el PC
- Averiguar por qué el encode pasa de 2 a 16–20 ms y la cola hasta 21 ms: espera por la GPU, orden de
  los trabajos o encode de un frame que ya es viejo.
- Candidatos, por medir: prioridad de la cola de composición, un solo frame en vuelo (el más nuevo),
  y límite de fps que deje aire a la GPU.
- *Puerta:* −10 ms de `pose_age` mediana en la misma escena, sin bajar fps.

### R5 — Opcional: predecir más
- Stick izquierdo (caminar) con la profundidad, igual que el giro.
- Avanzar un poco los objetos también en frames reales, solo con vectores de confianza alta. Es lo
  que más riesgo tiene de traer anomalías; no empezar sin R0.

## Orden
R0 → R1 → R2 → R3, con el diagnóstico de R4 en paralelo a R0. R5 solo si aún falta respuesta.

## Resultados (2026-12-26)

### R0
- Laboratorio: `ssw-lab recording DIR --depth --parallel --late N [--hands] --window DESDE:CUÁNTOS`.
  Toma un frame real y lo lleva a la pose de N refrescos después; lo compara con el frame real de
  ese momento. Sin `--hands` solo se mueve la cabeza (2ª iteración en frames reales); con `--hands`,
  las manos siguen al mando (1ª).
- Mejora sobre girar solo la imagen, alrededor de los mandos (dB, más es mejor, 37–38 frames por toma):

| Toma | Retraso | Solo cabeza | Con manos en vivo |
|---|---|---|---|
| 4-saludo | 28 ms | +0,06 | **+2,68** |
| 4-saludo | 56 ms | +0,04 | **+2,08** |
| 4-saludo (otro tramo) | 69 ms | −0,01 | **+1,97** |
| 5-frenar | 28 ms | −0,07 | **+4,43** |
| 5-frenar | 56 ms | −0,03 | **+3,64** |
| 5-frenar (otro tramo) | 69 ms | +0,07 | **+2,53** |
| 6-laser | 56 ms | +0,01 | +0,42 |

- `1-menu` no tiene mandos cerca: no sirve para ver un menú cortado. **R2 necesita una toma nueva con
  el Quick Menu abierto en la mano.**
- El laboratorio no simula la predicción del stick (R4 de Gemini).
- Visor: la línea `SSW fields` del registro añade `reflex2`, `real_warped`, `real_old_depth`,
  `real_unwarped`, `repeats_warped` y `hands`; el stick avisa al calibrarse o soltarse. Se lee por adb.
- PC: la línea `TELEM` añade `phase_sync` y `tail`.
- Sin hacer: el motivo por el que se rechaza una mano, y el adelanto de Phase Sync en el registro.

### R1
- La cola cuenta cada etapa una vez (con los datos de la sesión: 57 ms, antes 86).
- **Fallo añadido a la lista:** apuntaba a la hora de mostrar la imagen; ahora, a la hora en que el
  visor elige el frame.
- Ritmo igual al de antes de Reflex2; la fase se corrige poco a poco (retraso máximo 0,8 % del
  periodo) y nunca se espera si el juego va tarde. Con demasiado jitter no alinea.
- `phase-sync on|off` es el ajuste 53: se guarda, apagado por defecto y no se manda al visor.
- Simulación, mismos casos que arriba (36 ms de cola, jitter ±1,5 ms):

| Trabajo | Ritmo | fps sin / antes / ahora | Pose → visor sin / antes / ahora |
|---|---|---|---|
| 14 ms | 72 | 69,6 / 46,5 / 69,9 | 56,9 / 55,6 / 56,9 ms |
| 14 ms | 36 | 36,0 / 36,0 / 36,0 | 56,9 / 55,6 / 55,2 ms |
| 22 ms | 36 | 36,0 / 36,0 / 36,0 | 65,0 / 69,4 / 63,2 ms |
| 29 ms | 36 | 34,4 / 24,7 / 34,4 | 71,9 / 69,4 / 72,4 ms |

- Lo importante es no perder fps; alinear gana solo 1–2 ms cuando el juego llega al ritmo.
- Pendiente: A/B en el visor. Requiere servidor y `vrclient.so` nuevos, y APK para los contadores.

### R2
Causas de las anomalías de la 1ª iteración, vistas en las tomas y corregidas:

1. **El menú se cortaba al acabar la mano.** Ahora lo que se mueve con la mano y está unido a ella le
   pertenece hasta 45 cm (`HandConfig::grow_m`); los huecos interiores se rellenan.
2. **El fondo tapaba los dedos.** El fondo liso junto a la mano recibe su misma profundidad y se
   dibujaba encima. Las manos cuentan como 1,5 veces más cercanas al decidir qué va delante
   (`HAND_NEARER`, bit 31 de la palabra en `ssw_warp.vert`).
3. **Anclas sueltas dentro de la mano** (hasta 8 bloques) partían dedos: ahora van con ella. Los
   grupos grandes (menús y texto fijos) siguen quietos.

- Las manos se mueven igual en frames reales y sintéticos, y entran en 3 refrescos.
- Ajuste 54 `ssw-reflex2-hands 0..100` (se guarda, 100 por defecto, en vivo). 0 = 2ª iteración. Un
  visor nuevo con un servidor viejo se queda en 0; hacen falta servidor y APK nuevos.
- Escenas nuevas `room-menu-wave` y `room-menu-jerk`: una mano que sostiene un menú de 42 × 28 cm.
  Métrica nueva `tear`: diferencia de error entre puntos vecinos de lo que se mueve.

A 56 ms, menú sostenido que oscila (px codificados, por frame, sin contar el primero):

| | Solo cabeza | 22 cm (antes) | Objeto entero |
|---|---|---|---|
| Error en el segundo frame medido | 33,0 | 24,6 | 4,1 |

Alrededor de los mandos, mejora sobre girar solo la imagen (22 frames por
tramo; «antes» es la búsqueda a 22 cm):

| Toma | Antes | R2 |
|---|---|---|
| 4-saludo (desde 300) | +2,35 | +2,37 |
| 5-frenar (desde 120) | +2,94 | +3,15 |
| 5-frenar (desde 400) | +1,65 | +1,75 |

- `1-menu` y `3-stick`: idénticas con y sin manos; ningún bloque de menú se mueve.
- **Límites:** con movimientos muy rápidos aún se corta algún dedo (`4-saludo` 136, delante de otro
  avatar). El fondo pegado al objeto se estira algo más: el error del fondo fijo sube de ~1 a 2–3 px
  en los cuartos con menú. Cuando se deja de encontrar la mano no hay salida gradual.
- Falta: el visor, y una toma real con el Quick Menu en la mano.

### Prueba en el visor de R2 y paneles rígidos

Con `ssw-reflex2-hands 100` la respuesta fue muy buena, pero los menús se partían; con 0 los menús
seguían ondulando al moverse. La sala sintética no lo predijo. Las tomas nuevas `7-quickmenu` y
`8-menu-grande` (menús reales, 720 frames cada una) enseñan dos causas:

1. La mano se queda solo con los bloques que su única profundidad explica: un menú grande e
   inclinado se corta.
2. Los vectores por bloque son ruido en un panel oscuro que va deprisa, y además no pasan de
   63,5 px. Por eso ondulan los frames sintetizados, también con las manos a 0.

Ahora un menú viaja como **una sola transformación** (`panels.rs`, RFC-0007 §2.5, v0.31,
`SSW_PANELS_V1`):

- Su movimiento se mide en la imagen, de lejos a cerca, desde lo que hizo antes, lo que dicen los
  mandos y los vectores del campo. Si se pierde un panel conocido, se busca más lejos (±96 px).
- Es de una mano entero o no lo es, con memoria: el mando tiene que explicar su movimiento.
- Las gafas lo mueven con la profundidad de su plano. Una mano suelta (sin panel) sigue como en R2.

Medida nueva: bloques con detalle deformados más de un 25 % («rotos», por mil). También cuentan
los bordes que se destapan, así que no llega a 0. Presupuesto real (7,6 Mbps), media por toma:

| Toma | Sintetizados, R2 | Sintetizados, paneles | Reales a +1 refresco, R2 | Reales, paneles |
|---|---|---|---|---|
| 7-quickmenu (380, 420, 470) | 142 | 59 | 21 | 20 |
| 8-menu-grande (200, 410) | 148 | 62 | 2 | 1 |
| 4-saludo (300) | 123 | 107 | 86 | 80 |
| 5-frenar (120) | 123 | 107 | 110 | 99 |
| 6-laser (120) | 80 | 54 | 38 | 35 |

- Cerca de los mandos (dB sobre girar solo la imagen, sintetizados): `4-saludo` igual (+2,24);
  `5-frenar` 120 baja de +7,52 a +6,81.
- En los frames reales a 100 la media apenas cambia, pero la rotura es otra: antes el menú se partía por
  dentro; ahora va entero y lo que queda está en su borde (`7-quickmenu` 395, borde izquierdo).
- Coste: buscar manos y paneles sube de ~8 a ~11 ms por frame (picos de 16), en su propio hilo.
- **Límites:** hasta dos paneles por ojo; el láser y los iconos que flotan junto al menú siguen
  aparte.
