# SSW v2: menos anomalías en la imagen

2026-12-22 · Base revisada: `main` @ `f80702b`. **Solo plan, sin código.**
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
