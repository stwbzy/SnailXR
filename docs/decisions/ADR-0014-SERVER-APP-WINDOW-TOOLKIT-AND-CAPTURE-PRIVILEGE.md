# ADR-0014 — App «SnailXR Server»: ventana con `winit` aislado y privilegio de captura con `setcap` una vez

- Estado: aceptado por el dueño, 2026-12-02.
- Alcance: `apps/snailxr-hub` (nuevo), `tools/dist/`, `docs/plans/SERVER_APP_HUB_PLAN.md`.
- Plan: [SERVER_APP_HUB_PLAN](../plans/SERVER_APP_HUB_PLAN.md).

## Contexto

El dueño pidió una app de escritorio (AppImage) con asistente de primera ejecución que arranque
`snail-capture serve` y `snail-server serve`, y que muestre en un recuadro copiable todo comando que
necesite `sudo`. Dos cosas chocan con las reglas del repositorio:

1. **Ventana.** `snail-ui` (ADR-0009) pinta en CPU, pero no abre ventanas ni lee ratón, teclado o
   portapapeles. El workspace evita dependencias externas (ADR-0009/0010).
2. **Privilegio.** `snail-capture` necesita `CAP_SYS_ADMIN` (DRM `GETFB2`). El servidor y el helper
   comprueban que ambos extremos tienen el **mismo UID** (`SO_PEERCRED`) y un directorio `0700` del mismo
   UID, así que `sudo snail-capture serve` literal no funciona: el socket quedaría en el directorio de root
   y el servidor lo rechazaría. Un AppImage tampoco puede hacer `setcap` dentro de su montaje FUSE.

## Decisión

**Toolkit.** `winit` + `softbuffer` (+ `arboard` para el portapapeles) dibujando un `Panel` de `snail-ui`.
Viven en un **workspace anidado** (`apps/snailxr-hub`, con su `Cargo.lock`), excluido del workspace raíz
(`exclude` en el `Cargo.toml` raíz). Así el núcleo, el servidor, el visor y su APK siguen sin esas
dependencias y `snail-ui` no cambia de API. Todo lo que no sea ventana (supervisor, estados, pasos del
asistente, generación de comandos) va en `snail-hub-core` (F1), que sí está en el workspace raíz y se prueba sin pantalla. Su única
dependencia es `libc` (como `snail-capture`), aislada en `signal.rs`: sin ella no hay SIGTERM ni `kill` para
parar los procesos hijos en orden.

**Privilegio (opción A).** El asistente muestra **una vez** un único bloque `sudo` copiable que:

1. abre las tres reglas de cortafuegos (39450/udp, 39451/tcp, 39452/udp);
2. copia `snail-capture` a `/usr/local/libexec/snailxr/` como root y le aplica
   `setcap cap_sys_admin+ep`;
3. opcionalmente configura `uinput` para ratón y teclado.

Después la app lanza el helper **como el usuario**, sin `sudo` ni `pkexec`. Cada pieza tiene un botón
«Verificar» que comprueba su estado sin root. La app nunca ejecuta `sudo` por sí misma en F0–F5.

**Cierre de ventana.** Cerrar la ventana deja el servidor corriendo en segundo plano (decisión del
dueño). El supervisor vive en un proceso aparte (`snailxr-hub --daemon`) y la ventana se reengancha a
él al abrirse; «Detener servidor» es una acción explícita.

## Alternativas descartadas

| Opción | Por qué no |
|---|---|
| `sudo` en cada arranque | Es lo que se pidió literalmente, pero no funciona por la comprobación de UID; habría que relajarla (`--for-uid`), debilitando el modelo de seguridad. Queda como idea de F6 con `pkexec`. |
| Helper `setuid`/servicio de sistema | Más superficie con privilegios y cambios en el flujo de emparejamiento. |
| Dibujar con `snail-ui` + cliente Wayland propio (`libloading`) | Más código y sin X11. Queda como plan B si `winit` diera problemas; el *spike* no los encontró. |
| egui / iced / GTK / Qt | Segundo toolkit con su propia estética, y `snail-ui` ya tiene 4 apariencias y EN/ES (ADR-0009). Pesan más en el AppImage. |
| Web (Tauri, Electron) | Un navegador entero dentro del AppImage. |

## Verificación

*Spike* de F0 (`spike.rs`, retirado en F3 al llegar la ventana real; resultados en el plan §10): compila en el workspace
anidado sin tocar el `Cargo.lock` raíz; ventana, render, ratón y portapapeles funcionan en Hyprland
(Wayland) y en XWayland; primer fotograma en 2,7 ms; binario *release* de 5,9 MB.

## Consecuencias

- Un segundo `Cargo.lock` (206 paquetes) que revisar; `cargo build --workspace` raíz no compila la app, y
  CI debe compilarla aparte (`--manifest-path apps/snailxr-hub/Cargo.toml`).
- `snail-ui` no tiene escala HiDPI: F3 renderiza a tamaño físico y escala medidas y tema.
- Falta un widget de bloque de código (monoespaciado, ajuste de línea, *scroll*): `Ui::paragraph` recorta
  con «…», inaceptable para un comando que se va a copiar.
- El AppImage extrae el payload a `~/.local/share/snailxr/versions/<ver>/` (Proton no ve `/tmp` ni el
  montaje FUSE); el helper con `setcap` es una copia propiedad de root, no el del AppImage.

## Enmienda (2026-12-02): líquido por GPU y controles propios

El dueño eligió «Rocío» como diseño de la ventana: el menú del visor en el escritorio, con el líquido del
prototipo (reflejos, nácar, muelles con rebote). Dos cosas cambian, las dos **solo** en el workspace
anidado `apps/snailxr-hub`:

1. **`glutin` (EGL) + `glow`.** El líquido se pinta con el mismo shader GLSL ES 3.00 del prototipo
   aprobado. En CPU ese shader costaría del orden de cien milisegundos por fotograma, y el líquido de CPU de
   `snail-ui` es bastante más plano. Son ocho paquetes nuevos en su `Cargo.lock`: `glutin`,
   `glutin_egl_sys`, `glow` y `slotmap`, sus generadores de código y uno que solo usa macOS. `softbuffer` se queda: si no hay
   OpenGL, o lo dibuja la CPU (`llvmpipe`), la ventana usa el líquido de `snail-ui` con movimiento reducido.
   `SNAILXR_HUB_RENDERER=cpu` lo fuerza.
2. **Controles propios en vez de `snail_ui::Panel`.** Los de `snail-ui` tienen medidas fijas en píxeles para
   el visor y no conocen el teclado. La ventana necesita cualquier escala, ratón y teclado. Siguen saliendo
   de `snail-ui` las fuentes, los aspectos, el lienzo de CPU y el líquido de reserva; a `snail-ui` solo se le
   añade `Fonts::from_ttf`, para la monoespaciada de la app.

Con el visor puesto la ventana puede quedarse horas enfocada detrás del juego, así que el líquido deja de
flotar a los 20 s sin ratón ni teclado y no se pinta ningún fotograma que sea igual al anterior.

## Enmienda (2026-12-19): panel «Control» en la bandeja

El dueño eligió la propuesta «Control»: el servidor vive en un icono de la bandeja y todo lo de cada día cabe
en un panel que sale de él. Sustituye a los diseños «Rocío», «Perla» y «Vision», que se retiran con su
líquido y sus shaders. Claro u oscuro (o como el escritorio), siempre sólido, sin desenfoque.

1. **`ksni`** (StatusNotifierItem) pone el icono, y **`zbus`**, que ya trae `ksni`, lee el aspecto del
   escritorio (portal `Settings`) y el hueco que dejan las barras de Plasma. Sin bandeja, el mismo panel es
   una ventana normal.
2. **`wayland-client`** y **`wayland-protocols-plasma`**, que ya usaba `winit`, colocan el panel junto a su
   icono con `org_kde_plasma_shell`. Wayland no deja hacerlo de otra forma a un programa corriente: en otros
   escritorios Wayland decide el compositor. En X11 se pide la posición a la ventana.
3. **Un solo panel por usuario.** Abrir la app otra vez enseña el que ya hay (socket `panel-<id>.sock` en el
   directorio privado). Cerrar el panel no cierra la app; «Salir», en el menú del icono, sí.
4. `glutin`, `glow` y `softbuffer` siguen: los mismos planos y textos se pintan con un shader pequeño o, sin
   OpenGL, con la CPU. Nada se redibuja si el fotograma sería igual al anterior.
