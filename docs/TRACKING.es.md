# Tracking: FBT estimado y trackers físicos (SlimeVR) desde el visor

*[English](TRACKING.md)*

Guía de uso de **Tracking** en el menú del visor (protocolo v0.17, `TRACKING_V1`). Por defecto no hay trackers de cuerpo: los activas tú.

## Abrirlo

Abre el menú (mantén el joystick derecho) y pulsa **Tracking** en la columna. Las páginas de arriba cambian con la
fuente: Fuente, Ajustar (o Resets con SlimeVR) y las medidas del cuerpo.

Si el PC tiene un `snail-server` anterior a v0.17, las filas salen apagadas y lo dicen.

## Fuente de los trackers

En la primera fila eliges **quién da los trackers al juego**:

- **Apagado:** el juego no recibe trackers de cuerpo.
- **Estimado:** SnailXR calcula cadera, pies, rodillas, pecho y codos con el casco y los mandos
  (ver «FBT estimado»).
- **SlimeVR:** los trackers físicos que SlimeVR ya conectó a SnailXR.
- **Standable:** trackers virtuales de Standable v3.1+ alojados de forma nativa en Linux mediante `snail-standable-host`.
- **Meta XR FBT-E** (protocolo v0.23, `META_BODY_V1`): seguimiento corporal completo desde el propio visor Meta Quest (`XR_FB_body_tracking` / `XR_META_body_tracking_full_body`), con supervisor de estabilidad, bloqueo de piernas y reinicio de calibración en el visor (**Reiniciar calibración**).
- **PICO FBT-E** (experimental, sin probar en una PICO real): la misma fuente en unas gafas PICO, a partir de sus **PICO Motion Trackers** (`XR_BD_body_tracking`). Los trackers tienen que estar emparejados, puestos y calibrados (**Calibrar los trackers** abre la app de PICO); sin ellos, usa «Estimado». Tiene el mismo supervisor y bloqueo de piernas, y no usa el ajuste de altura.

Solo la fuente elegida escribe los trackers, así que el estimado y SlimeVR no se pisan. Al
cambiar de fuente, el juego pierde los trackers anteriores un instante y recibe los nuevos sin
reiniciarse.

**Pasar a SlimeVR** (activado por defecto): si aparecen trackers físicos y la
fuente es Apagado o Estimado, cambia sola a **SlimeVR** y lo avisa. Nunca activa el estimado por
su cuenta: si los trackers físicos se apagan, se queda en SlimeVR sin trackers. Si eliges otra
fuente a mano con los trackers puestos, se respeta hasta que se desconecten y vuelvan.

**Ya no hace falta `--fbt`.** Lo que cambias aquí se guarda solo, 2 s después, en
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

### Calibrar el avatar en VRChat (T-pose automática)

Con la fuente en **Estimado**, pulsa **Calibrate FBT** en VRChat y mira al frente. No hace falta
ponerse en T ni apretar los gatillos (pensado para que valga también sentado; falta probarlo en
el visor):

1. El servidor ve en el log de VRChat que el avatar está esperando la calibración (vibración corta).
2. Durante 1–2 s los trackers hacen una T-pose genérica, con tus proporciones, colgada del casco,
   igual que el avatar. El casco y la posición de los mandos no se tocan.
3. El servidor aprieta los dos gatillos por ti. Cuando VRChat confirma, los trackers vuelven al
   estimado (dos vibraciones).

Si VRChat no responde a tres intentos hay una vibración larga: los gatillos vuelven a ser tuyos y
puedes calibrar a mano como siempre. Con **SlimeVR** o **Apagado** no hace nada, ni lee el log.

- VRChat debe escribir su log (lo hace salvo que se desactive en sus ajustes). No hacen falta ni
  OSC, ni «IK Debug Logging», ni «One Handed Calibration».
- Si cambiaste en SteamVR el botón que confirma la calibración, confírmala a mano.
- `SNAILXR_VRC_AUTO_TPOSE=0` lo desactiva. `SNAILXR_VRC_LOG_DIR` indica la carpeta de
  `output_log_*.txt` si VRChat no está en una biblioteca de Steam normal.
- Esto calibra el **avatar**. Tu altura y el suelo siguen siendo los de «Calibrar» de la burbuja.

**Por qué el log y no OSC.** Standable activa dos ajustes de VRChat, «IK Debug Logging» y «One
Handed Calibration» (según el port a WiVRn, por OSC), y lee el log. El OSC público de VRChat no
avisa de la calibración, y `TrackingType` no cambia durante ella (lo midió VR Motion Recorder). Aquí sobran los dos ajustes: las
líneas que usamos salen siempre, y SnailXR controla los dos gatillos. La detección (mismo avatar
recargado, IK de cuerpo completo y sin medida inmediata) está explicada en
`apps/snail-server/src/vrchat_log.rs`; con cinco logs reales encontró las 9 calibraciones de 27
cargas de avatar con cuerpo completo, sin falsos positivos.

## SlimeVR

SnailXR habla con SlimeVR por dos vías:

1. **Poses** (socket `SlimeVRDriver`): casco y mandos van a SlimeVR y sus trackers
   vuelven al juego. Basta con tener SlimeVR Server en marcha.
2. **Control** (puerto de la interfaz de SlimeVR, `ws://127.0.0.1:21110`, protocolo SolarXR):
   lista de trackers, resets, pausa y proporciones. Necesita la ventana/servidor de SlimeVR
   abierto.

La fila **Trackers** dice el estado: «Los trackers funcionan. Los resets necesitan la
ventana de SlimeVR abierta» (solo poses), «No se encuentra SlimeVR Server» o «desactivado en este
PC».

- **Trackers:** cuántos ve SlimeVR. Al apuntar a la fila, el pie del menú enseña dónde está cada uno
  y su batería, con un `!` en los que han perdido la señal.
- **Resets:** **Yaw** (rápido, solo orientación), **Completo** (recto, mirando al frente) y
  **Montaje** (postura de esquí, aprende cómo están atados). **Retardo** de 0, 3 o 5 s para tener
  tiempo de ponerte en postura.
- **Pausar tracking:** congela el esqueleto de SlimeVR.

Variables de entorno en el PC: `SNAILXR_SLIMEVR=0` apaga el puente de poses,
`SNAILXR_SOLARXR=0` apaga solo el control y `SNAILXR_SOLARXR_PORT` cambia el puerto.

## Standable (v3.1+ en Linux)

Con la rama `open-beta` de Standable en Steam (que incluye `bin/linux64/driver_standable.so`),
al elegir **Standable** como fuente (`tracking standable`), `snail-server` lanza bajo demanda el
host nativo `snail-standable-host` para cargar el driver de Standable sin SteamVR, alimentarle
casco y mandos y recoger sus hasta 8 trackers virtuales hacia `snail-vrclient`.

- **UI de Standable:** abre Standable normal con Steam; se conecta por TCP local (`127.0.0.1`) al
  driver cargado por `snail-standable-host`. Además `openvr/bin/vrpathreg.sh` responde al registro de
  drivers (`standable_setup`) y `snail-vrclient` expone `IVRChaperoneSetup_006/007`.
- **Puertos:** el driver usa el puerto TCP fijo `39741` y la ventana de Standable el `39742`. Caen en
  el rango efímero de Linux, así que otro programa (p. ej. Steam) puede quedarse con uno al azar. Si
  el `39741` está ocupado, `snail-server` dice en el log quién lo tiene y espera a que se libere.
  `install.sh --with-standable-ports` los reserva para que no ocurra; `snailxr-doctor` lo comprueba.
- **Variables de entorno:** `SNAILXR_STANDABLE=0` desactiva el puente, `SNAILXR_STANDABLE_DIR`
  fuerza la carpeta de instalación de Standable y `SNAILXR_STANDABLE_HOST` apunta a un binario
  `snail-standable-host` concreto.

## Proporciones

Páginas **Torso**, **Piernas** y **Brazos** y, en SlimeVR, **Offsets** y **Manos**. Cada medida se
arrastra o sube y baja 0,5 cm con `−` y `+`; mantener pulsado repite. Se envía al soltar.
**Todas las medidas · Restablecer** vuelve a los valores por defecto.

- **Estimado:** las medidas salen de la altura; las que cambias a mano dejan de marcar «auto». La
  cabeza (altura de los ojos) y el suelo fijan la cadena vertical: las piernas dan la altura de la
  cadera y la **columna** toma lo que queda, por eso no se edita. Si una combinación no cabe en tu
  altura (piernas demasiado largas), el PC la rechaza. Se guardan en `tracking.conf`
  (`body_proportions=upper_leg:470,...`).
- **SlimeVR:** las guarda **SlimeVR**. El visor las lee y las cambia, y la ventana de SlimeVR
  muestra lo mismo. Si las cambias en la ventana, el visor se actualiza solo.

## Consola del servidor

- `tracking off|estimated|slimevr|standable`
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
