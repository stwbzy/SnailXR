# FBT estimado: caminar y sentarse naturales (CS-0…5)

Fecha: 2026-12-24. Base: `feat/fbt-lying` (be20e82).
Estado: **CS-0…5 hechas, solo validación sintética**; falta el visor. Solo servidor: ni APK, ni protocolo, ni menú.
Validación **sintética**, sin sesiones nuevas en el visor.

## Resultado

Persona sintética de 1,70 m con la híbrida, 22 secuencias de personas reales
(Carnegie Mellon, fuera del repositorio) y 18 min de pie de grabaciones propias.

| Caminar | Antes | Ahora | Personas |
| :--- | :--- | :--- | :--- |
| Pasos/min a 0,3 / 0,7 / 1,3 m/s (antes = `original`) | 180 / 169 / 91 | 57 / 80 / 109 | 53 / 80 / 110 |
| Giro del pie al despegar / en el vuelo / al pisar | 0° | −31° / −48° / +12° | −38° / −57° / +13° |
| Subida y bajada de la cadera, secuencias reales | 6,8 cm | 3,9 cm | 2,9 cm |
| Hacia atrás a 0,5 m/s, pasos/min | 121 | 69 | 68 |
| De lado / en diagonal, alcance de la pierna | 1,14 / 1,35 | 1,03 / 1,09 | |
| Pies casi cruzados en grabaciones (híbrida) | 7,6 % | 0,8 % | |
| Pierna estirada más de un 8 % (híbrida) | 3,9 % | 1,1 % | |

| Sentarse | Antes | Ahora | Objetivo |
| :--- | :--- | :--- | :--- |
| Cadera al inclinarse sobre la mesa | 21 cm | 0 cm | < 3 cm |
| Cadera al mirar a los lados | 8 cm | 0 cm | < 2 cm |
| Pasos al levantarse | 2–3 | 0 | 0–1 |
| Velocidad máxima en 2,2 s | 0,89 m/s | 0,63 m/s | ≤ 0,45 m/s, **no se alcanza** |

**Lo que queda flojo:** de lado y en diagonal da unos 105 pasos/min (la ley
humana, medida hacia delante, daría 70–80); los pies se cruzan un momento en
medias vueltas rápidas; al dejarse caer en la silla la cadera llega a 1,7 m/s.
Las grabaciones no guardan la velocidad del visor: en vivo puede variar algo.
Acostado da lo mismo que la versión 4, milímetro a milímetro.

## De dónde se parte

- La marcha dinámica y la híbrida (d2d1171, db73580, 0c85e89; 2026-12-20)
  **ya están** en el `main` local y en esta base.
- Son opcionales: sin `SNAILXR_GAIT=hybrid` el servidor usa `Original`. Los
  5 arranques que guarda el registro del PC dicen `estimated gait = original`.
- No está integrado el PR #131 de SnailXR-dev (`GaitModel`, `body-lab gait`,
  escenarios de marcha). Se portan a mano sus medidas y escenarios: las dos
  historias de git no tienen base común.
- `public/main` va 3 commits por delante del `main` local. No tocan
  `snail-body` ni `body-lab`, pero chocan con el menú Parado/Sentado en 4
  archivos. No hace falta traerlos para esto.

## Medidas (persona sintética de 1,70 m)

### Caminar

Humano = `paso = √(60 · 0,0065 · v)`, el modelo del plan MAR.

| Velocidad | Humano | `original` | `hybrid` |
| :--- | :--- | :--- | :--- |
| 0,3 m/s | 53/min, 34 cm | 180/min, 10 cm | 57/min, 31 cm |
| 0,5 m/s | 68/min, 44 cm | 169/min, 18 cm | 67/min, 45 cm |
| 0,7 m/s | 80/min, 52 cm | 169/min, 25 cm | 80/min, 53 cm |
| 1,0 m/s | 96/min, 62 cm | 155/min, 39 cm | 95/min, 63 cm |
| 1,3 m/s | 110/min, 71 cm | 91/min, 86 cm | 109/min, 71 cm |

| Forma del paso | `original` | `hybrid` | Objetivo |
| :--- | :--- | :--- | :--- |
| Talón del pie de apoyo | nunca sube | nunca sube | sube antes de despegar |
| Punta al despegar / al pisar | 0° / 0° | 0° / 0° | hacia abajo / hacia arriba |
| Punto más alto del vuelo | 48 % | 52–58 % | primer tercio |
| Subida y bajada de la cadera | 0–6 cm | 5–7 cm | 2–4 cm |
| Doble apoyo a 0,3 / 1,3 m/s | 14 / 6 % | 38 / 4 % | 40 / 22 % |
| Pasos en un trayecto de 0,5 m | 4 | 2 | 2 |
| Pasos tras frenar desde 0,8 m/s | 3 | 1 | 1 |

**Lectura:** la híbrida ya resuelve *cuándo* y *cuánto*. Lo que queda de araña
es la *forma*: la suela pega plana al suelo hasta el último instante, sube en
vertical, cae plana, y la cadera se hunde para que la pierna alcance.

**Reserva:** el balanceo de la cabeza sintética usa el mismo modelo humano, así
que la cadencia de la híbrida sale favorecida. CS-0 lo comprueba sin esa ayuda.

### Sentarse en una silla

| Medida | Hoy | Objetivo |
| :--- | :--- | :--- |
| Cadera al inclinarse sobre la mesa, ya sentado | se desliza **21 cm** | < 3 cm |
| Cadera al mirar a los lados, ya sentado | 8 cm | < 2 cm |
| Velocidad máxima al sentarse despacio (2,2 s) | 0,89 m/s | ≤ 0,45 m/s |
| Fases al sentarse despacio e inclinado | de pie → agachado → sentado | de pie → sentado |
| Pasos al levantarse | 2–3 | 0–1 |

**Causas:**
1. No existe el asiento: la cadera cuelga siempre de la cabeza.
2. El cambio a «sentado» se decide a mitad de la bajada (0,7–1,7 s después de
   empezar) y se mezcla con un temporizador fijo de 0,36 s (`BLEND_S`), no con
   lo que falta por bajar. De ahí el tirón.
3. El torso sentado solo se inclina según hacia dónde mira la cabeza.

## Diseño

### Caminar: la híbrida decide, un pie nuevo ejecuta

- Se conserva su red y su elección de pie, momento y destino.
- **Pie con tres apoyos:** talón al pisar, planta, y punta al despegar. Lo que
  no se mueve es el punto de apoyo, no el tobillo.
- Se separan dos ideas que hoy son una: `contacto` (soporta peso) y `planted`
  (tracker quieto, velocidad cero).
- **Vuelo:** sale rodando sobre la punta, la rodilla va delante, el pie pasa
  bajo y pisa de talón.
- **Cadera:** con el talón arriba la pierna de atrás llega sin hundirla.
  Oscilación pequeña, desplazamiento hacia el pie de apoyo y giro suave.
- Pasos cortos, de lado, hacia atrás y giros: rodado proporcional a la
  longitud, casi cero en un reajuste.

### Sentarse: un asiento de verdad

- **Bajada guiada por el recorrido:** la mezcla avanza con la altura de la
  cadera, no con un reloj. Si la persona se detiene, el avatar también.
- **Gesto:** torso adelante, cadera atrás y abajo, torso arriba al apoyar. Los
  pies no se mueven.
- **Asiento fijo:** al quedarse quieta, la cadera se ancla. Inclinarse o mirar
  gira el torso *sobre* ella. Se suelta al levantarse, o si la cabeza queda
  fuera del alcance del tronco (cambio de sitio).
- **Levantarse:** torso adelante, peso a los pies, piernas que se estiran. No
  se dan pasos hasta estar arriba.
- El mismo anclaje sirve sentado en la cama (perfil «Sentado»), conservando
  la regla de la versión 4 para incorporarse.

## Etapas

Un commit local por etapa; cada una deja todo funcionando.

| Etapa | Qué | Termina cuando |
| :--- | :--- | :--- |
| **CS-0 Medir** | Estas medidas pasan a `body-lab` con límites. Caminatas difíciles: sin balanceo, manos quietas, pasos arrastrados, velocidad cambiante, estaturas 1,50–1,90. Vista animada antes/después | Los números de arriba se repiten solos |
| **CS-1 Asiento** | Ancla de cadera, bajada por recorrido, levantarse; silla y cama | Tabla de sentarse |
| **CS-2 Pie** | Tres apoyos, vuelo nuevo, `contacto`/`planted` | Punta fija en apoyo; talón y punta como en la tabla |
| **CS-3 Cadera** | Oscilación, peso, giro y doble apoyo | Tabla de forma |
| **CS-4 Transiciones** | Arrancar, parar, girar, lado, atrás, andar → sentarse → andar | Sin saltos ni pies cruzados |
| **CS-5 Cierre** | Híbrida mejorada por defecto (`SNAILXR_GAIT=original` vuelve atrás), paquete | Todas las pruebas |

CS-1 va primero porque es independiente de los pies y es la queja más reciente.

## Cómo se valida sin visor

1. **Escenarios sintéticos** con límites automáticos.
2. **Movimiento humano capturado** (propuesta): unas pocas secuencias públicas
   de Carnegie Mellon. La cabeza y las manos entran al estimador; pies y cadera
   reales sirven de respuesta correcta. Se quedan fuera del repositorio. La red
   se entrenó con esa base, así que en marcha puede salir favorecida; la forma
   del pie y sentarse no dependen de ella.
3. **Grabaciones que ya existen**, solo para que acostarse, agacharse y
   sentarse en la cama no empeoren.

**Lo que esto no puede decir:** cómo dobla VRChat el pie y la rodilla con el
talón levantado. Solo se ve en el visor; por eso se conserva la vuelta atrás.

## Riesgos

- Un asiento mal detectado dejaría la cadera clavada: se suelta en cuanto la
  cabeza queda fuera del alcance del tronco.
- Un pie que rueda deja de publicar velocidad cero: se comprueba que quieto de
  pie sigue inmóvil.
- La red híbrida falla más en giros rápidos y pasos cortos (lo dice su README):
  si duda, manda la distancia recorrida.

## Fuera

Moverse con el joystick, correr, saltar, reentrenar la red y tocar el visor.
