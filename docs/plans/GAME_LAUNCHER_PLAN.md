# Lanzador rápido de juegos VR (GL-0..6)

Al conectar las gafas sale un panel pequeño con los iconos de los últimos juegos
VR del usuario (1 a 3). Con el láser se elige uno y el PC lo abre. El panel dura
20 segundos; después los mismos juegos quedan en el menú, sección PC, debajo de
la dirección del PC, mientras no haya un juego VR abierto.

Estado (2026-12-25): GL-0 a GL-6 hechas. Diseño elegido: **Isla**. El usuario lo
probó con las gafas (servidor y APK v59) y funcionó bien, sin pedir ajustes.

## 1. Qué ve el usuario

1. Se conecta y ve su escritorio (sin juego VR). Aparece el panel.
2. Un juego: panel compacto. Dos o tres: el mismo panel, más ancho. Sin juegos
   VR conocidos no sale nada.
3. Pulsa un icono: la tarjeta pasa a «Abriendo…» hasta que el juego se conecta a
   SnailXR. Si no llega en 90 s, lo dice y deja reintentar.
4. Si no elige nada, a los 20 s se va.
5. Para volver a verlo: menú → PC → página «PCs», debajo de la IP.

| Situación | Panel al conectar | Juegos en el menú |
| --- | --- | --- |
| Conectado, sin juego VR | sí, 20 s | sí |
| Conectado con un juego VR ya abierto | no | no |
| Se abre un juego VR por cualquier vía | se cierra | se ocultan |
| Se cierra el juego VR | no vuelve a salir solo | sí |
| Reconexión sin juego VR abierto | sí, otra vez 20 s | sí |
| Emparejando, alarma sonando o modo sueño | espera o no sale | sí |

Los 20 s cuentan desde que el panel se ve (iconos listos y gafas puestas), y se
pausan mientras el láser está encima, para que no desaparezca al ir a pulsar.
Una × lo cierra antes. Sistema → Visor → «Juegos al conectar» lo apaga (activado por
defecto).

## 2. Qué juegos salen

Reunir los datos en el servidor (`apps/snail-server/src/games/`):

| Dato | Fuente | Comprobado en este PC |
| --- | --- | --- |
| Es VR, seguro | Registro propio: al conectarse un juego a SnailXR se lee su `SteamAppId` (`SO_PEERCRED` → `/proc/<pid>/environ`) y se guarda la hora | `VRChat.exe` es quien abre `frame.sock` y su entorno trae `SteamAppId=438100` (GL-0) |
| Es VR, según Steam | `config/steamapps.vrmanifest` | VRChat y PAYDAY 2; Steam no lo toca desde el 12 oct |
| Última partida | `LastPlayed` del mismo `appmanifest_*.acf` | igual que `localconfig.vdf`, con 1 s de diferencia como mucho |
| Instalado y nombre | `steamapps/appmanifest_*.acf` en todas las bibliotecas | sí |

- Entra un juego si está instalado **y** es VR por el registro propio o por el
  manifiesto. Se ordenan por última partida y se toman 3. Si el registro propio
  tiene hora se usa esa: la de Steam también cuenta partidas sin VR.
- Con los datos de hoy saldría solo VRChat (PAYDAY 2 no está instalado). Basis
  aparecerá tras abrirse una vez con esta versión.
- Descartado: buscar `openvr_api`/`openxr_loader` en la carpeta del juego.
  Blender y Standable las traen y no son juegos VR.
- Descartado: `appcache/appinfo` (formato nuevo sin documentar) y la web de Steam
  (enviaría fuera los juegos del usuario).
- Rutas de Steam nativo y Flatpak, reutilizando `library_paths` de
  `vrchat_log.rs`. Se relee al conectar y cuando un juego se cierra, en un hilo
  aparte.
- Primera versión: solo Steam. Juegos externos quedan para después.

### Iconos

1. `~/.local/share/icons/hicolor/256x256/apps/steam_icon_<id>.png` (VRChat lo tiene).
2. Icono de 256 px dentro del `.exe` del juego (VRChat y Basis lo tienen).
3. Si no hay, una ficha con la inicial y el nombre.

El icono de la caché de Steam es de 32 px: se vería borroso. El servidor lo deja
en PNG de 192 × 192 y como mucho 64 KB. El repo no tiene decodificador de
imágenes: hace falta la dependencia `png` (Rust puro) en PC y gafas, pasando por
`deny.toml`.

## 3. Abrir el juego

- Las gafas mandan solo el `app_id`. El servidor comprueba que está en la lista
  que él mismo envió y monta la orden; nunca llega un comando ni una URL.
- Orden: `steam steam://launch/<id>/VR`, la URL que Steam pone en su manifiesto.
  `steam://rungameid/<id>` no: con VRChat abre el diálogo «Select launch option»
  (GL-0). `launch/…/VR` también abre en VR un juego fuera del manifiesto (Basis).
  En Flatpak,
  `flatpak run com.valvesoftware.Steam …`.
- Si Steam está cerrado, arrancaría como hijo del servidor y moriría con él: se
  lanza separado (`systemd-run --user --scope`, o grupo de procesos propio).
- Una orden a la vez; se rechaza si ya hay un juego VR conectado.
- «Abierto» = ese juego se conectó a SnailXR, no que Steam aceptara la orden.

## 4. Protocolo

Capacidad `GAME_LAUNCHER_V1` y cuatro mensajes por el canal de control fiable:

| Mensaje | Sentido | Contenido |
| --- | --- | --- |
| `GameList` (55) | PC → gafas | `vr_active`, hasta 3 × {`app_id`, hash del icono, minutos desde la última partida, nombre ≤ 64 bytes} |
| `GameIcon` (56) | PC → gafas | hash, tamaño total, posición, hasta 480 bytes |
| `GameRequest` (57) | gafas → PC | pedir un icono (hash) o abrir un juego (`app_id`) |
| `GameLaunchStatus` (58) | PC → gafas | `app_id`, abriendo · abierto · error (motivo); responde a cada orden |

- `vr_active` sale del servidor (`client_connected`). No basta con mirar si el
  vídeo es de escritorio: sin permiso de captura no hay escritorio aunque no haya
  juego.
- Las gafas guardan los iconos por hash; solo se envían la primera vez, un trozo
  por vuelta del bucle para no retrasar los mandos.
- Números: `main` va por la 0.29 (bit 32, mensaje 54). Este plan usa **0.30, bit
  33 y mensajes desde el 55**.
- Con un PC o un APK antiguo todo funciona igual, sin lanzador.

## 5. Panel en las gafas

`apps/snail-quest/src/menu/game_launcher.rs`, con el patrón de
`workspace_dock.rs` (lógica pura y probada, dibujo aparte).

- **Diseño «Isla»** (elegido en GL-2; maqueta en
  <https://claude.ai/artifact/37paVkeemmAzGujJKAzZeo>): cápsula baja con los
  iconos en fila y, a la derecha, el nombre y «Hace …» del juego señalado (el
  último si no se señala ninguno). Los últimos 5 s pone «Se cierra en N s».
- **Tamaño** (a ajustar en las gafas): alto 8,4 cm; ancho 25,4, 32,4 o 39,4 cm
  según 1, 2 o 3 juegos. Icono de 6 cm. El fallo mide 48 cm: «… no entró en VR»,
  «Mira Steam en el PC» y «Reintentar». Una sola textura; el ancho se recorta con
  `OverlayQuad.crop`, como el dock.
- **Sitio**: a 1,05 m, unos 14° por debajo de la mirada, delante de la pantalla.
- **Aspecto**: el cristal oscuro visionOS de los avisos y del reloj, con entrada
  y salida de `toast.rs`.
- **Capas**: `MAX_OVERLAY_LAYERS` está en 15 y Arpa usa las 15; sube a 16. Quest
  compone 16 en total y el peor caso documentado es 14, así que cabe con una más.
  Al abrir el menú se va; al teclado y al dock los tapa mientras dura.

### Seguimiento «por bloques»

Partir de `Watch::follow` (reloj flotante): quieto hasta que la cabeza se aleja,
y entonces se desliza a su nuevo sitio.

- Quieto mientras la mirada esté a menos de 18° en horizontal o 12° en vertical
  del sitio donde se colocó, o la cabeza se mueva menos de 25 cm.
- Al pasarse, espera 0,25 s (un vistazo rápido no lo mueve) y va al sitio nuevo en
  unos 0,45 s, sin rebote. Se detiene del todo al llegar.
- Giro: mira siempre a los ojos y se mantiene derecho; no copia la inclinación
  de la cabeza. Tumbado usa la regla actual de `place_in_gaze`.
- Si la cabeza gira muy rápido (> 60° de golpe) se desvanece y reaparece delante
  en vez de cruzar la vista.
- Con el láser encima o el gatillo pulsado no se mueve.
- «Reducir movimiento»: cambia de sitio con un fundido.

Los avisos salen unos 13° por encima de la mirada y el panel 14° por debajo, así
que no se pisan. El panel va antes que la pantalla en `classify_desktop_targets`,
así el ratón del PC no se mueve debajo.

## 6. Juegos en el menú

En Arpa, sección PC, página «PCs» (la de la lista con la IP): una franja al final
con los mismos iconos, solo con sesión activa y `vr_active` apagado. La página
muestra 5 filas; con franja 4: hasta 4 PCs, o 3 y «Otros PCs». El menú Rocío
antiguo no la lleva.

## 7. Fases

| Fase | Qué | Se da por buena cuando |
| --- | --- | --- |
| GL-0 | Pruebas sin tocar el producto: identificar el juego por su PID (Proton y Flatpak), abrir VRChat con `launch/…/VR` con Steam abierto y cerrado | VRChat entra en VR sin diálogo en el escritorio |
| GL-1 | Servidor: lista, registro propio, iconos y lanzamiento, con `ctl games` y `ctl launch` | la lista de este PC es correcta y VRChat se abre desde la terminal |
| GL-2 | Maqueta viva del panel (1, 2 y 3 juegos, abriendo, error) | el usuario elige |
| GL-3 | Protocolo y red en las dos puntas, caché de iconos | pruebas de compatibilidad con versiones viejas |
| GL-4 | Panel: dibujo, 20 s, seguimiento, láser y manos | pruebas de lógica y prueba en las gafas |
| GL-5 | Franja en el menú y ajuste «Juegos al conectar» | aparece y se oculta según la tabla de la sección 1 |
| GL-6 | Prueba completa en Quest y documentación | sesión real: conectar, abrir, cerrar, reabrir desde el menú |

La integración de SSW/FBT ya está en `main` (`343b0f2`), así que nada bloquea
GL-3. Todo en local, sin push.

### Resultados de GL-0 (2026-12-25, sin gafas conectadas)

| Prueba | Resultado |
| --- | --- |
| VRChat con `launch/438100/VR`, Steam abierto | sin diálogo; `VRChat.exe` a los 20 s; carga el cliente de SnailXR y reconoce «Meta Quest 3S» |
| VRChat con `rungameid/438100` | diálogo para elegir VR o escritorio; descartado |
| Identificar el juego | `VRChat.exe` tiene la conexión a `frame.sock`, comparte espacio de PID con el servidor y trae `SteamAppId`. `SO_PEERCRED` no se leyó en el propio servidor (ptrace lo impide); se cubre en GL-1 |
| VRChat con Steam cerrado, `launch/438100/VR` | Steam arranca solo y VRChat entra en VR sin diálogo; proceso a los 36 s, ventana a los 40 s |
| Basis Labs (3157090, fuera del manifiesto), `launch/3157090/VR` | sin diálogo y en modo OpenVR, pero cayó a escritorio: sus opciones de lanzamiento fijan `VR_OVERRIDE` a una compilación borrada (`Init_InterfaceNotFound`) |
| La misma orden de Basis sin `VR_OVERRIDE`, fuera de Steam | conecta por SnailXR con «Meta Quest 3S» y lleva `SteamAppId=3157090` |
| Steam Flatpak | pendiente: no está instalado aquí |

Consecuencias para GL-1:

- El juego se identifica por `SteamAppId`, nunca por el nombre del proceso:
  el de Basis pasa a llamarse «Unity Main Thre».
- Un juego puede abrirse y no entrar en VR. `GameLaunchStatus` da el
  lanzamiento por bueno solo cuando el juego conecta con SnailXR; si no, avisa.
  El tiempo de espera debe cubrir el arranque de Steam en frío.

### Resultados de GL-1 (2026-12-25, sin gafas conectadas)

Hecho en `apps/snail-server/src/games/`, con `ctl games` y `ctl launch <id>`.
Probado con un servidor aparte (otros puertos y carpeta), sin tocar el instalado:

- `ctl games` da VRChat con su icono de Steam (7 KB). Basis Labs entra en cuanto
  se conecta un proceso con su `SteamAppId`, con el icono de su `.exe` (14 KB).
- `ctl launch 438100` abre VRChat en 19 s; sigue abierto al parar el servidor.
- Se rechaza un juego fuera de la lista, un segundo lanzamiento y abrir con otro
  juego VR conectado.
- El registro propio está en `~/.local/state/snailxr/vr_games`.
- Pendiente: ver «abierto en VR» con un juego real; hace falta instalar este
  servidor, porque los juegos conectan con el instalado.

### Resultados de GL-3 (2026-12-25, sin gafas conectadas)

- Protocolo 0.30 con vectores de bytes fijos y la matriz de versiones 0.5 a 0.30:
  con un PC o un APK antiguo no se negocia el lanzador y nada más cambia.
- El servidor envía un solo mensaje del lanzador por vuelta del bucle; relee los
  juegos al conectar las gafas. Unas gafas sin emparejar nunca lo reciben.
- En las gafas, `games.rs` guarda la lista, los iconos por hash (se conservan al
  reconectar) y la orden de abrir. Aún no se dibuja nada.
- Una prueba de ida y vuelta con el cliente y el servidor reales por loopback
  cubre lista, icono, abrir, otro juego VR abierto y cierre.
- Pendiente: probarlo por wifi con las gafas, junto con el panel.

### Resultados de GL-4 (2026-12-25, sin gafas conectadas)

- `menu/game_launcher.rs` con sus pruebas: 20 s con pausa al señalar, espera de
  iconos (2,5 s como mucho), gafas puestas, menú, alarma y sueño; seguimiento por
  bloques, tumbado y al caminar; abrir, fallo y reintento.
- Una prueba del menú completo comprueba que tapa la pantalla para el láser y que
  el gatillo que cierra el panel no hace clic en el escritorio de detrás.
- Los dibujos salen iguales que la maqueta (`SNAIL_DUMP_VISION_RGBA_DIR`).
- Distinto de la maqueta: la × sigue también en «Abriendo…». Steam puede
  preguntar algo en el escritorio y el panel quedaría delante hasta 90 s.
- Si la pantalla del PC está a menos de 1,17 m, el panel se acerca y encoge para
  quedar delante con el mismo tamaño aparente.
- Pendiente: probarlo con las gafas y ajustar distancia, altura y umbrales.

La prueba `without_a_vr_app_a_desktop_session_streams_the_captured_monitor` falla
igual en `main` (`343b0f2`) sin estos cambios.

### Resultados de GL-5 (2026-12-25, sin gafas conectadas)

- `menu/arpa/games.rs`: la franja, siempre a la misma altura sobre la ayuda. Se
  abre al soltar el gatillo; si la lista cambia con el gatillo pulsado, no abre.
- Un fallo se dice en la tarjeta («No entró en VR») y encima («Mira Steam en el
  PC»); al señalarla pone «Reintentar».
- Entra y sale con fundido. Con más de 4 PCs sale sin él, porque la quinta fila
  ocupa su sitio al momento.
- Tarjetas de 104 px de alto (124 en la maqueta), para dejar sitio a 4 filas.
- «Juegos al conectar» (`games_on_connect`), activado por defecto. Encenderlo
  cuenta desde la siguiente conexión; la franja no depende de él.

### Resultados de GL-6 (2026-12-25, Quest 3S)

- El usuario confirma que funciona bien. No pidió cambios de distancia, altura
  ni seguimiento: quedan los valores de GL-4.
- No consta prueba aparte por wifi ni con Steam Flatpak.

## 8. Riesgos

- **El PID no lleva al juego** (contenedor de Steam o Flatpak): el cliente VR
  enviaría su propio `SteamAppId` al conectarse; cambia el IPC local.
- **Steam enseña un diálogo** (actualización, nube, elegir modo): no se puede
  pulsar por el usuario; las gafas dicen «Míralo en el escritorio», que está
  detrás del panel.
- **El seguimiento molesta**: los umbrales son constantes en un solo sitio y se
  ajustan en GL-4 con las gafas puestas.

## 9. Decidido con el usuario (2026-12-25)

1. Los juegos van en la sección PC del menú **de las gafas**, bajo la IP.
2. El panel sale en cada conexión o reconexión en modo desktop, y solo entonces:
   cerrar un juego VR no lo muestra.
3. Los 20 s se pausan con el láser encima.
