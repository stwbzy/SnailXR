# Dock de workspaces (WS-0..3)

Cambiar de workspace de Hyprland desde el visor sin tocar el escritorio ni usar
Super + número. Con el láser cerca del borde derecho de la pantalla salen desde
detrás de ella unas tarjetas, una por workspace; al detenerse en una (dwell
corto) o al pulsar el gatillo, el PC cambia a ese workspace. Al alejar el láser
las tarjetas vuelven a esconderse detrás de la pantalla.

El diseño visual de las tarjetas es provisional: este plan solo cubre cómo se
integra en SnailXR.

## Fases

| Fase | Qué | Commit |
| --- | --- | --- |
| WS-0 | Servidor: lee los workspaces de Hyprland y cambia de workspace con códigos de tecla reservados | `9264707` |
| WS-0b | Protocolo 0.23: mensaje `WorkspaceList` y capacidad `WORKSPACES_V1` | `d246554` |
| WS-1 | Quest: red, estado y lógica del dock (springs, dwell, gatillo) | `a30084c` |
| WS-2 | Quest: dibujo junto a la pantalla y láser | `a418f0a` |
| WS-3 | Ajuste «Dock de workspaces» y esta documentación | |

## PC (`apps/snail-server/src/workspaces.rs`)

- Solo con Hyprland: `available()` mira si existe su socket. Sin Hyprland el
  servidor no anuncia `WORKSPACES_V1` y el visor no muestra el dock.
- Un hilo `snailxr-workspaces` escucha `.socket2.sock` y vuelve a leer
  `hyprctl -j workspaces` y `-j monitors` cuando cambia algo. Cada lectura sube
  una revisión; la sesión manda `WorkspaceList` solo cuando la revisión cambia.
- Cambiar de workspace pasa por un hilo `snailxr-ws-switch` que junta las
  peticiones seguidas y ejecuta
  `hyprctl dispatch 'hl.dsp.focus({ workspace = N })'` (Hyprland 0.57, Lua), y si
  falla, `hyprctl dispatch workspace N`.
- El cambio actúa sobre el monitor con el foco, igual que Super + número.

## Protocolo (0.23)

- `MessageType::WorkspaceList = 51`, solo con `WORKSPACES_V1` (`1 << 26`)
  negociada.
- Carga: `sequence: u32`, `count: u8` y `count` entradas de 3 bytes
  `{id, windows, flags}`; máximo 16, sin nombres.
- `flags`: `1` visible en algún monitor, `2` con el foco. Ids estrictamente
  crecientes en `1..=16`; una entrada con foco también es visible; como mucho
  una con foco.
- El visor pide el cambio con un `KeyEvent` pulsado de código reservado
  `0x2d0 + (id − 1)` (`workspace_select_code`), igual que la distribución de
  teclado (`0x2f0..`). Necesita `KEYBOARD_V1`.
- Servidor y APK tienen que actualizarse juntos para tener el dock; con una
  versión vieja en cualquiera de los dos lados la sesión funciona sin él.

## Visor

- Estado: `DesktopView.workspaces_available` y `workspaces`;
  `select_workspace` mueve el foco al instante (optimista) y la lista del PC lo
  confirma.
- Lógica (`menu/workspace_dock.rs`, `DockPresence`): se despierta con el láser
  en la franja derecha de la pantalla (4,5 cm) o sobre el dock; abre con un
  spring rápido y cierra 0,35 s después de perderlo (0,6 s tras cambiar). Dwell
  de 0,14 s; el gatillo cambia al momento. Una tarjeta dispara una sola vez hasta
  salir de ella, y nunca la del workspace activo. Hasta 8 tarjetas: con más, se
  guarda la del workspace activo.
- Dibujo: una capa más (`DOCK`, tope de capas declaradas 14 → 15) pegada al
  borde derecho y un poco detrás del plano de la pantalla; con pantalla curva va
  en el extremo del arco. Como las capas de OpenXR no se tapan entre sí, el
  efecto de salir de detrás se hace recortando la textura (`OverlayQuad.crop` →
  `imageRect`): no hay que repintar mientras se desliza.
- Láser: el dock va antes que la pantalla en `classify_desktop_targets`; encima
  de él el ratón del PC no se mueve. Vibración leve al pasar a otra tarjeta y
  más marcada al cambiar.
- No sale en modo zen, con el menú abierto, mientras se arrastra la pantalla o
  se mantiene un clic, ni si el PC no manda lista.
- «Reducir movimiento» quita el rebote del spring.

## Ajuste

Escritorio → Vídeo → «Dock de workspaces», activado por defecto. Se guarda en
`snailxr_settings.conf` como `workspace_dock=off` solo cuando está apagado; es
local y el PC no lo ve. Sin un PC compatible la ayuda de la fila lo explica.

## Pendiente

- Prueba en el visor: que el Quest acepte 15 capas, el recorte en plano y en
  curva, el dwell y el gatillo, y el cambio real en Hyprland.
- Diseño final de las tarjetas.
- Varios monitores: hoy cambia el monitor con el foco.
