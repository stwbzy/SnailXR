# Tracking: FBT estimado y trackers físicos (SlimeVR) desde el visor

Guía de uso de la burbuja **Tracking** (plan `docs/plans/TRACKING_BUBBLE_PLAN.md`, protocolo v0.17
`TRACKING_V1`). Por defecto no hay trackers de cuerpo: los activas tú.

## Abrir la burbuja

Abre el menú (mantén B). A la derecha de la lente hay dos gotas: **Streamers** arriba y
**Tracking** debajo. Al tocar una, su panel se abre **encima de la lente**; la lente y las gotas
del menú se ocultan mientras tanto. La **X** del panel lo pliega y vuelve al menú.

La gota Tracking solo aparece si el PC tiene un `snail-server` con v0.17 o posterior.

## Fuente de los trackers

Arriba del panel eliges **quién da los trackers al juego**:

- **Apagado:** el juego no recibe trackers de cuerpo.
- **Estimado:** SnailXR calcula cadera, pies, rodillas, pecho y codos con el casco y los mandos
  (ver «FBT estimado»).
- **SlimeVR:** los trackers físicos que SlimeVR ya conectó a SnailXR (PR #109).

Solo la fuente elegida escribe los trackers, así que el estimado y SlimeVR no se pisan. Al
cambiar de fuente, el juego pierde los trackers anteriores un instante y recibe los nuevos sin
reiniciarse.

**Usar SlimeVR al detectar trackers** (activado por defecto): si aparecen trackers físicos y la
fuente es Apagado o Estimado, cambia sola a **SlimeVR** y lo avisa. Nunca activa el estimado por
su cuenta: si los trackers físicos se apagan, se queda en SlimeVR sin trackers. Si eliges otra
fuente a mano con los trackers puestos, se respeta hasta que se desconecten y vuelvan.

**Ya no hace falta `--fbt`.** Lo que cambias en la burbuja se guarda solo, 2 s después, en
`~/.config/snailxr/tracking.conf` (junto a `server.conf`) y se carga al arrancar. `--fbt 3|6|8`
sigue funcionando y tiene prioridad sobre el archivo.

## FBT estimado

- **Trackers:** 3 (cadera y pies), 6 (más rodillas y pecho) u 8 (más codos).
- **Calibrar:** cuenta atrás de 3 s para ponerte recto, mirar al frente y dejar caer los brazos.
  También vale el gesto de mantener los dos gatillos y los dos grips 3 s.
- **Fijar suelo:** con un mando apoyado en el suelo.
- **Recolocar pies:** vuelve a poner los pies bajo el cuerpo.
- **Altura** (auto = la de la calibración), **Suavizado**, **Longitud de paso** y **Sentado**
  (auto, siempre, nunca).

## SlimeVR

SnailXR habla con SlimeVR por dos vías:

1. **Poses** (socket `SlimeVRDriver`, PR #109): casco y mandos van a SlimeVR y sus trackers
   vuelven al juego. Basta con tener SlimeVR Server en marcha.
2. **Control** (puerto de la interfaz de SlimeVR, `ws://127.0.0.1:21110`, protocolo SolarXR):
   lista de trackers, resets, pausa y proporciones. Necesita la ventana/servidor de SlimeVR
   abierto.

El panel muestra el estado: «SlimeVR conectado», «Los trackers funcionan. Los resets necesitan la
ventana de SlimeVR abierta» (solo poses), «No se encuentra SlimeVR Server» o «desactivado en este
PC».

- **Lista de trackers físicos:** dónde está cada uno (muslo, tobillo, pie, cadera…), su estado
  (verde OK, amarillo ocluido u ocupado, rojo error) y la batería.
- **Resets:** **Yaw** (rápido, solo orientación), **Completo** (recto, mirando al frente) y
  **Montaje** (postura de esquí, aprende cómo están atados). **Retardo** de 0, 3 o 5 s para tener
  tiempo de ponerte en postura.
- **Pausar tracking:** congela el esqueleto de SlimeVR.

Variables de entorno en el PC: `SNAILXR_SLIMEVR=0` apaga el puente de poses,
`SNAILXR_SOLARXR=0` apaga solo el control y `SNAILXR_SOLARXR_PORT` cambia el puerto.

## Proporciones

Botón **Proporciones** en Estimado y en SlimeVR. Grupos **Torso**, **Piernas**, **Brazos** y, en
SlimeVR, **Avanzado** (desplazamientos). Cada fila sube o baja 0,5 cm; mantener pulsado repite.
**Restablecer todo** vuelve a los valores por defecto.

- **Estimado:** las medidas salen de la altura; las que cambias a mano dejan de marcar «auto». La
  cabeza (altura de los ojos) y el suelo fijan la cadena vertical: las piernas dan la altura de la
  cadera y la **columna** toma lo que queda, por eso no se edita. Si una combinación no cabe en tu
  altura (piernas demasiado largas), el PC la rechaza. Se guardan en `tracking.conf`
  (`body_proportions=upper_leg:470,...`).
- **SlimeVR:** las guarda **SlimeVR**. El visor las lee y las cambia, y la ventana de SlimeVR
  muestra lo mismo. Si las cambias en la ventana, el visor se actualiza solo.

## Consola del servidor

- `tracking off|estimated|slimevr`
- `fbt off|3|6|8` (el ajuste antiguo: un número activa el estimado)
- `set body_auto_real off`
- `body calibrate|floor|reset|status`
- `save` escribe `server.conf` y `tracking.conf`

## Compatibilidad

- Visor v0.16 (solo `BODY_V1`) con este PC: la pestaña **Ajustes › Cuerpo** sigue funcionando y
  activa o apaga el estimado con el ajuste 24.
- Visor v0.17 con un PC anterior: no aparece la gota Tracking.
- SolarXR: implementado sin dependencias nuevas (WebSocket y FlatBuffers mínimos). Los índices de
  campos se verificaron contra el código generado de `SlimeVR/SolarXR-Protocol` (rev `00c38a6`):
  su verificador acepta nuestros mensajes y leemos bien los suyos. Si una versión de SlimeVR no
  responde a algo, el panel dice «Esta versión de SlimeVR no lo permite» en lugar de colgarse.
  La versión de SlimeVR con la que se probó en hardware se anotará aquí.

## Pruebas en hardware pendientes

Lista en `docs/plans/TRACKING_BUBBLE_PLAN.md`, sección «Checklist en hardware (TRK-8)».
