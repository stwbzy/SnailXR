# Instalar SnailXR

*[English version](INSTALL.md)*

SnailXR transmite PCVR desde un PC con Linux a una Meta Quest por la red local. Tiene dos partes: el
**lado PC** (un AppImage, o este tarball) y la **app del visor** (un APK). Ninguna necesita Rust ni el código fuente.

## Qué se ha probado

SnailXR se ha probado de extremo a extremo en una configuración de referencia:

| Parte | Probado | Experimental (puede no funcionar) |
| --- | --- | --- |
| Visor | Meta Quest 3S | Quest 3, Quest Pro, Quest 2, otros visores |
| GPU | Intel Arc A750 | otras Intel, AMD (VA-API), NVIDIA (NVENC) |
| Escritorio | Hyprland (Wayland), distribución basada en Arch | KDE, GNOME, otros compositores, X11, otras distribuciones |
| Steam | paquete nativo | Steam de Flatpak, Steam Snap |

Se agradecen informes de otras configuraciones; incluye la salida de `snailxr-doctor`.

## Requisitos

- Linux x86_64 con glibc (el instalador comprueba la versión mínima de todos los binarios incluidos).
- Herramientas estándar POSIX/GNU: `bash`, `awk`, `diffutils` (`cmp`) y coreutils. **No necesita Python ni `jq`** (tampoco para el registro de drivers/runtime OpenVR con `vrpathreg.sh`).
- Una GPU con codificación de vídeo por hardware y controlador Vulkan.
  - Intel/AMD: `libva` y el controlador VA-API (`intel-media-driver`, o el VA-API de Mesa).
  - NVIDIA: el controlador propietario, una compilación que incluya NVENC y `libva` (`snail-server` enlaza dinámicamente `libva.so.2` y `libva-drm.so.2`).
- PipeWire con `pipewire-pulse`, o PulseAudio, y `pactl` (audio y micrófono).
- Steam con Proton, para juegos OpenVR. SteamVR no se usa (tanto `install.sh` como `snailxr-doctor` detectan runtimes competidores como SteamVR, ALVR, WiVRn y Envision).
- PC y visor en la misma red local (muy recomendable: PC por cable y wifi de 5 o 6 GHz), o un cable USB-C de datos con `adb`.
- Opcional: `libcap` / `libcap2-bin` (`setcap`/`getcap` para `--with-capture`), `procps` (`sysctl` para `--with-standable-ports`), `android-tools` / `adb` (instalar el APK y conexión por cable USB en un clic), `libva-utils` (`vainfo` para comprobar el codificador en `snailxr-doctor`), `vulkan-tools` (`vulkaninfo` para detectar varias GPU), `notify-send` (muestra el código de emparejamiento como notificación), `ffmpeg` (clips en `.mp4`).

## 1. Instalar el lado PC

### Con ventana (AppImage)

Descarga `SnailXR_Server-<versión>-x86_64.AppImage` de la
[página de releases](https://github.com/stwbzy/SnailXR/releases), hazlo ejecutable y ábrelo:

```sh
chmod +x SnailXR_Server-*-x86_64.AppImage
./SnailXR_Server-*-x86_64.AppImage
```

Va por tres pasos: instalar SnailXR para tu usuario, dar los permisos que falten con una sola orden
que copias y pegas en una terminal, y emparejar el visor (haz antes la sección 2). La app nunca pide
la contraseña ni ejecuta nada como administrador.

Instala lo mismo que el tarball de abajo, sin el servicio, y añade **SnailXR Server** al menú de
aplicaciones. Después se puede borrar el AppImage. Para actualizar, abre el nuevo. Cerrar la ventana
deja el servidor en marcha; *Este PC > Salir y detener* lo termina.

**Iniciar con el PC.** *Este PC > Iniciar con el PC* hace que SnailXR Server arranque (sin ventana)
cada vez que entras en tu sesión, y el ajuste dice cómo lo hizo: con el autoarranque de KDE, GNOME,
Xfce y similares (`~/.config/autostart/snailxr-hub.desktop`), o con un servicio de usuario de systemd
(`~/.config/systemd/user/snailxr-hub.service`) en Hyprland, Sway, niri, i3 y otros gestores de
ventanas que no inician nada por sí solos. Si la sesión no tiene ninguno, la app muestra la línea que
añadir a la configuración de tu gestor de ventanas (nunca edita esos archivos). Arranca al entrar en
la sesión, no antes: la captura de pantalla y el sonido la necesitan. Lo mismo desde una terminal:
`snailxr-hub autostart status|enable|disable|fix-conflicts`. Si activaste `snailxr.service`, la app
ofrece desactivarlo, porque dos servidores no pueden compartir el puerto.

- `Cannot mount AppImage`: instala `fuse3`, o añade `--appimage-extract-and-run`.
- La ventana va lenta o se ve mal: ábrela con `SNAILXR_HUB_RENDERER=cpu`.
- No la uses junto con `snailxr.service`: `systemctl --user disable --now snailxr`.

### Con la terminal (tarball)

Descarga `snailxr-<versión>-linux-x86_64.tar.gz` y su `.sha256` de la
[página de releases](https://github.com/stwbzy/SnailXR/releases) y ejecuta:

```sh
sha256sum -c snailxr-<versión>-linux-x86_64.tar.gz.sha256
tar -xzf snailxr-<versión>-linux-x86_64.tar.gz
cd snailxr-<versión>
./install.sh --enable
```

**No** uses `sudo`. El instalador solo trabaja dentro de tu carpeta personal:

| Qué | Dónde |
| --- | --- |
| Programas y runtime OpenVR | `~/.local/share/snailxr/` |
| Órdenes `snail-server`, `snailxr-doctor`, `snailxr-zink`, `snailxr-uninstall` | `~/.local/bin/` |
| SnailXR Server en el menú de aplicaciones | `~/.local/share/applications/`, `~/.local/share/icons/` |
| Servicio | `~/.config/systemd/user/snailxr.service` |
| Registro OpenVR | `~/.config/openvr/openvrpaths.vrpath` (se guarda el fichero anterior) |

`--enable` arranca el servidor ahora y en cada inicio de sesión. Si el autoarranque de la app de
escritorio (`snailxr-hub.service` o `snailxr-hub.desktop`) ya está activado, `./install.sh --enable`
avisa y evita activar `snailxr.service` a la vez para que dos servidores no peleen por los puertos
`39450-39452`. Sin `--enable`, arráncalo cuando quieras jugar con `systemctl --user start snailxr`,
o ejecuta `snail-server serve` en una terminal (escribe `quit` o pulsa Ctrl+C para pararlo).
`./install.sh --help` muestra las demás opciones (los programas hablan inglés).

Mientras hay un visor conectado, el servidor pone sus dispositivos virtuales como salida de audio y
micrófono por defecto, y después restaura los anteriores.

### Funciones opcionales que necesitan root

Todas están desactivadas salvo que las pidas. El instalador muestra las órdenes exactas antes de
ejecutarlas con `sudo`. Puedes añadirlas más tarde ejecutando
`~/.local/share/snailxr/current/install.sh` con la opción.

- `--with-capture`: captura DRM/KMS opcional sin sobrecarga para ver el monitor del PC en VR.
  Instala un pequeño programa auxiliar en `/usr/local/libexec/snailxr/` con la capacidad
  `cap_sys_admin` (es una capacidad amplia; el programa solo lee los búferes de pantalla y solo
  admite procesos de tu propio usuario). En equipos multiusuario puedes restringir su ejecución a un
  grupo dedicado (`0750 root:snailxr`) con `tools/install_capture_helper.sh --group snailxr` y
  `sudo usermod -aG snailxr "$USER"`. **Sin root ni `--with-capture`**, `snail-server` usa
  automáticamente `xdg-desktop-portal` + PipeWire (DMA-BUF, con fallback a SHM); puedes forzarlo
  con `SNAILXR_CAPTURE_BACKEND=portal` o exigir el auxiliar con `kms`.
- `--with-uinput-rule`: controlar el ratón y el teclado del PC desde VR. Añade una regla udev para
  que tu sesión pueda escribir en `/dev/uinput`. Ojo: cualquier programa que ejecutes podrá entonces
  inyectar pulsaciones.
- `--with-standable-ports`: recomendado si usas Standable FBE. Su driver necesita el puerto TCP fijo
  39741, que Linux puede dar a cualquier otro programa (Steam, por ejemplo); entonces los trackers no
  arrancan. Reserva 39741-39742 con un fichero en `/etc/sysctl.d/`.

### Comprobar el PC

```sh
snailxr-doctor
```

Cada línea `FAIL` o `WARN` trae una solución propuesta. (Si la orden no se encuentra, usa
`~/.local/bin/snailxr-doctor`.)

## 2. Instalar la app del visor

1. **Activa el modo desarrollador** (una vez). Crea una organización de desarrollador en
   <https://developers.meta.com/horizon/> con la cuenta Meta del visor y, en la app Meta Horizon del
   teléfono, abre los ajustes del visor y activa el *Modo desarrollador*.
2. Conecta la Quest al PC con un cable USB-C de datos, ponte el visor y acepta
   *Permitir depuración USB*.
3. Descarga `snailxr-<versión>-quest.apk` y su `.sha256` de la misma release e instálalo, con
   **SideQuest** (arrastra el APK a la ventana) o con **adb** (paquete `android-tools` en Arch y
   Fedora, `adb` en Debian/Ubuntu):

```sh
sha256sum -c snailxr-<versión>-quest.apk.sha256
adb devices
adb install -r snailxr-<versión>-quest.apk
```

4. En el visor, abre la biblioteca de apps y lanza **SnailXR** (está en *Orígenes desconocidos*).

Usa el APK y el tarball del PC de la **misma release**.

## 3. Conectar y emparejar

La primera vez hay que emparejar el visor con el PC. Así otros dispositivos de tu red no pueden
conectarse.

1. Arranca el servidor en el PC (SnailXR Server lo arranca al abrirse).
2. En el visor, el menú de SnailXR se abre solo cuando no hay ningún PC conectado (después: mantén
   pulsado el **clic del joystick derecho** 1 segundo). Elige tu PC en *PCs en tu red*, usa *IP manual*, o conecta
   un cable USB-C de datos (con `adb` instalado y depuración USB permitida) y pulsa **Conectar por
   cable USB** en SnailXR Server (o elige *Cable USB* en el visor).
3. El visor muestra *Emparejar con este PC* y el **PC muestra un código de 4 dígitos**: en
   la ventana de SnailXR Server, como notificación de escritorio, en la terminal donde corre `snail-server serve` o, con el servicio, en
   el registro:

```sh
journalctl --user -u snailxr -f
```

4. Escribe el código en el visor. Vale 120 segundos y un solo uso. Tras 3 intentos fallidos se
   bloquea 60 segundos, y la espera se duplica cada vez (hasta 15 minutos).

Las siguientes veces el visor conecta sin preguntar. Para gestionar los visores emparejados en el PC:

```sh
snail-server pairings list
snail-server pairings forget <client_id o prefijo>
snail-server pairings reset
```

**Cifrado y límites del emparejamiento:** desde SnailXR `0.4.0` (protocolo `v0.31`,
`TRANSPORT_AEAD_V1`), una vez emparejado, **ChaCha20-Poly1305 AEAD** con claves de sesión derivadas
con **HKDF-SHA256** cifra y autentica automáticamente tanto el canal de control TCP (`39451/tcp`:
ajustes, ratón/teclado, gamepad, lanzamiento de juegos) como el tráfico en tiempo real (`39452/udp`
o TCP por USB: vídeo, audio, micrófono, tracking, háptica) con ventana anti-replay de 256 paquetes y
roaming UDP autenticado. Aun así, el **intercambio inicial del código de 4 dígitos** podría atacarse
por fuerza bruta offline si alguien lo captura, y versiones anteriores (`<= v0.30`) no negocian
cifrado. Empareja siempre en una red local de confianza o por USB y no expongas los puertos a
internet.

El idioma del menú (inglés o español) es la opción *Idioma* (*Language*) de los ajustes del menú.

## 4. Cortafuegos

Si el PC tiene cortafuegos, abre estos puertos **solo para tu red local**:

| Puerto | Uso |
| --- | --- |
| 39450/udp | descubrimiento |
| 39451/tcp | control |
| 39452/udp | vídeo, audio, tracking |

Sustituye `192.168.0.0/24` por tu red (mírala con `ip -4 route`).

ufw:

```sh
sudo ufw allow from 192.168.0.0/24 to any port 39450 proto udp
sudo ufw allow from 192.168.0.0/24 to any port 39451 proto tcp
sudo ufw allow from 192.168.0.0/24 to any port 39452 proto udp
```

firewalld (usa la zona de tu red doméstica):

```sh
sudo firewall-cmd --permanent --zone=home --add-port=39450/udp --add-port=39451/tcp --add-port=39452/udp
sudo firewall-cmd --reload
```

El instalador nunca toca el cortafuegos.

## 5. Jugar

Arranca el servidor, conecta el visor y lanza un juego OpenVR desde Steam (con Proton). Normalmente
**no hacen falta opciones de lanzamiento en Steam**. Si algo falla:

| Caso | Opciones de lanzamiento (juego > Propiedades) |
| --- | --- |
| Sacar un registro del runtime para informar de un fallo | `SNAILXR_LOG=1 %command%` |
| SteamVR se queda una y otra vez con el registro OpenVR | `VR_OVERRIDE="$HOME/.local/share/snailxr/current/openvr" %command%` |
| Juego VR nativo antiguo en OpenGL en Linux (Mesa Zink / diagnóstico) | `snailxr-zink %command%` (o `MESA_LOADER_DRIVER_OVERRIDE=zink %command%`; mejor usar `-force-vulkan` o Proton/DXVK si está disponible — ver `docs/OPENGL_ZINK.md`) |

SteamVR vuelve a registrarse cuando arranca. Para devolver el registro a SnailXR:

```sh
~/.local/share/snailxr/current/install.sh --register-only
```

**Steam de Flatpak** (experimental, sin probar): el instalador registra también el runtime dentro de
`~/.var/app/com.valvesoftware.Steam/` y ejecuta `flatpak override --user` para que Steam pueda leer
las carpetas de SnailXR. Reinicia Steam después. `--no-flatpak-steam` lo omite.

## Ajustes

- Las opciones del servidor para el servicio van en `~/.config/snailxr/service.env`; después,
  `systemctl --user restart snailxr`. Por ejemplo, en un PC con dos GPU:

```sh
SNAILXR_SERVE_ARGS=--render-node /dev/dri/renderD129
```

- Los ajustes de stream cambiados desde el visor se guardan en `~/.config/snailxr/server.conf`.
- El plugin espejo de OBS Studio viene compilado en `obs/snailxr-source.so`. En SnailXR Server,
  «Este PC» → **Instalar plugin de OBS** lo copia a OBS nativo y/o al OBS Flatpak (sin root), o desde
  una terminal: `~/.local/share/snailxr/current/bin/snailxr-hub obs install`. Después reinicia OBS.
- El mismo plugin trae la fuente «Cámara de VRChat (SnailXR)»: la cámara Spout de VRChat, sin
  parámetros de lanzamiento. El botón también escribe las unidades de usuario `snail-spout.socket`
  y `snail-spout.service`. Arrancan `bin/snail-spout-bridge` solo mientras OBS muestra la fuente, y
  este sale solo un minuto después. Sin systemd, arranca tú `bin/snail-spout-bridge serve`.

## Problemas frecuentes

| Síntoma | Prueba |
| --- | --- |
| El visor no muestra el PC | misma red y subred, cortafuegos, que el router no aísle clientes; usa *IP manual* |
| El servicio no arranca | `journalctl --user -u snailxr -n 50`; puede que ya haya otro `snail-server` en marcha |
| `journalctl --user` no muestra nada | algunos sistemas no guardan registro de usuario; ejecuta `snail-server serve` en una terminal |
| El juego arranca en el monitor y no en VR | `snailxr-doctor` (sección OpenVR runtime) y reinicia el juego |
| Aviso sobre el búfer de envío | `sudo sysctl -w net.core.wmem_max=8388608` |
| No se ve el escritorio en VR | `--with-capture` y luego `systemctl --user restart snailxr` |

## Actualizar

Descomprime la release nueva, ejecuta otra vez su `./install.sh` y después
`systemctl --user restart snailxr`. Instala el APK nuevo con `adb install -r`. Se conservan ajustes y
emparejamientos. Si usas la captura de escritorio, añade `--with-capture` para actualizarla también.

## Desinstalar

```sh
snailxr-uninstall          # conserva ajustes y visores emparejados
snailxr-uninstall --purge  # los borra también
```

Para el servicio, quita lo que añadió el instalador (pregunta antes de usar `sudo` para las partes de
root) y restaura tu runtime OpenVR anterior. Si otro programa cambió `openvrpaths.vrpath` después de
la instalación, solo se quita la entrada de SnailXR. Las reglas de cortafuegos que añadiste tú se
quedan.

En el visor: quita SnailXR desde la biblioteca de apps, o ejecuta
`adb uninstall io.github.stwbzy.snailxr`.
