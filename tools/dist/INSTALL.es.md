# Instalar SnailXR

*[English version](INSTALL.md)* · *[Guía web interactiva](https://stwbzy.github.io/SnailXR/guide.html)* · *[Matriz de compatibilidad](https://stwbzy.github.io/SnailXR/compatibility.html)*

SnailXR transmite PCVR desde un PC con Linux a una Meta Quest (o visores OpenXR independientes en fase experimental) por la red local. Tiene dos partes: el
**lado PC** (un AppImage, este tarball o el flake de NixOS) y la **app del visor** (un APK). Ninguna necesita Rust ni el código fuente en distribuciones Linux convencionales.

## Qué se ha probado

SnailXR se ha probado de extremo a extremo por el autor en Intel Arc A750 + Meta Quest 3S y ha sido verificado por la comunidad en NVIDIA NVENC + Meta Quest 2:

| Parte | Probado / Verificado | Experimental (se agradecen reportes) |
| --- | --- | --- |
| Visor | Meta Quest 3S (autor), Meta Quest 2 (comunidad) | Quest 3, Quest Pro, PICO (Neo3 / 4 / 4 Ultra), Samsung Galaxy XR (Android XR), HTC Vive Focus 3 / XR Elite / Vision, Play For Dream MR, Valve Steam Frame (vía Lepton), visores OpenXR Android genéricos |
| GPU | Intel Arc A750 (autor), NVIDIA NVENC (comunidad) | otras Intel, AMD (VA-API), Vulkan Video opcional |
| Escritorio | Hyprland (Wayland), distribución basada en Arch | KDE, GNOME, Cinnamon, Xfce, X11, Fedora, Ubuntu/Debian, Pop!_OS, Linux Mint, Xubuntu, SteamOS/Bazzite, NixOS, Void Linux (glibc) |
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

### En NixOS (flake)

**No** instales el tarball FHS precompilado en NixOS (sus binarios esperan `/lib64/ld-linux-x86-64.so.2` y
las opciones de root esperan `/usr/local` y `/etc` modificables). Si quieres probar el AppImage en NixOS,
ejecútalo con `appimage-run` (`programs.appimage.enable = true;`). Para una instalación declarativa nativa,
usa el `flake.nix` y `nixosModules.default` de SnailXR:

```nix
# flake.nix
inputs.snailxr.url = "github:stwbzy/SnailXR";

# En los módulos de tu configuración de NixOS:
inputs.snailxr.nixosModules.default
{
  services.snailxr = {
    enable = true;
    # Abre 39450/udp, 39451/tcp y 39452/udp en todas las interfaces; en portátiles o
    # redes públicas déjalo en false y ábrelos solo en tu interfaz LAN.
    openFirewall = true;
    # Opcional: instala la app de escritorio con bandeja (pon enableUserService = false si la usas):
    # enableHub = true;
    # Opcional: reserva TCP 39741-39742 para Standable FBE:
    # enableStandablePorts = true;
  };
}
```

Tras `nixos-rebuild switch`, ejecuta una vez con tu usuario normal (sin root) para copiar `vrclient.so` y
el runtime OpenXR a `~/.local/share/snailxr/current` (para que el contenedor `pressure-vessel` de Steam
pueda cargarlos y el garbage collector de Nix no rompa `~/.config/openvr/openvrpaths.vrpath`):

```sh
snailxr-setup-nixos
snailxr-doctor
```

Vuelve a ejecutar `snailxr-setup-nixos` cada vez que actualices el input del flake para mantener
`vrclient.so` sincronizado.

### Notas por distribución y escritorio (Arch, Fedora, Ubuntu/Pop!_OS/Mint/Xubuntu, Void, GNOME)

- **Arch Linux:** Instala `libva`, `libva-utils`, `vulkan-icd-loader`, `pipewire-pulse`, `android-tools`,
  `ffmpeg`, además del controlador de tu GPU (`intel-media-driver` + `vulkan-intel`, `mesa` +
  `vulkan-radeon`, o `nvidia-utils`) y `fuse3` si usas el AppImage. Si `adb devices` muestra
  `no permissions`, instala `android-udev`. También hay un `PKGBUILD` local en `packaging/aur/`
  (`makepkg -si` y luego `snailxr-setup --enable`).
- **Fedora:** Instala `libva`, `libva-utils`, `vulkan-loader`, `pipewire-pulseaudio`, `android-tools`
  y `fuse3`. Para codificación VA-API H.264/HEVC en GPU AMD o Intel, instala los controladores de RPM
  Fusion (`mesa-va-drivers-freeworld` o `intel-media-driver`). Abre los puertos LAN con `firewalld`.
- **Ubuntu / Debian / Pop!_OS / Linux Mint / Xubuntu:** Instala tanto `libva2` **como `libva-drm2`**
  (`snail-server` enlaza dinámicamente `libva-drm.so.2`), además de `libvulkan1`, `vainfo`,
  `pipewire-pulse`, `adb`, `ffmpeg` y tu controlador VA-API (`intel-media-va-driver` /
  `intel-media-va-driver-non-free` en Intel, `mesa-va-drivers` en AMD; en las ISO NVIDIA de Pop!_OS
  NVENC ya viene listo, pero `libva2` y `libva-drm2` siguen siendo necesarios). Para el AppImage,
  instala `fuse3` (SnailXR usa el runtime Type-2 con FUSE 3, no el antiguo `libfuse2`) o pasa
  `--appimage-extract-and-run`. Para permisos USB de `adb`, instala `android-sdk-platform-tools-common`.
  En **Linux Mint** (Cinnamon) y **Xubuntu** (Xfce), la bandeja del sistema funciona de serie; en
  sesiones X11, usa `--with-capture` para ver el escritorio en VR.
- **Void Linux (glibc, sin systemd):** Las releases precompiladas requieren la edición **glibc** de
  Void Linux (en Void **musl** hay que compilar desde el código fuente). Instala `libva`, `libva-utils`,
  `vulkan-loader`, `pipewire`, `android-tools`, `fuse3`, `ffmpeg` y el controlador de tu GPU
  (`intel-media-driver`, `mesa-vaapi` o `nvidia`) con `xbps-install`. Como Void usa `runit` en lugar de
  `systemd`, usa el AppImage (arranca con XDG autostart o la config de tu WM) o instala el tarball con
  `./install.sh --no-service` y ejecuta `snail-server serve` (o un servicio `runit` de usuario).
- **GNOME (Wayland / X11):** GNOME puro (Fedora, Arch, Debian) no muestra iconos en la bandeja del
  sistema (StatusNotifierItem) por defecto. Instala la extensión de GNOME Shell **AppIndicator and
  KStatusNotifierItem Support** (preinstalada en Ubuntu Desktop) para ver el icono de SnailXR Server;
  sin ella, al cerrar la ventana el servidor sigue corriendo y puedes reabrir la ventana desde el menú
  de aplicaciones o ejecutando `snailxr-hub`. Ver el escritorio en VR funciona **sin root** en GNOME
  Wayland mediante `xdg-desktop-portal-gnome` + PipeWire.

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

Si `adb devices` muestra `no permissions` (o `????????????`), instala las reglas udev de Android en tu PC
(`android-udev` en Arch, `android-sdk-platform-tools-common` en Ubuntu/Debian, o
`services.snailxr.enableQuestUdev = true` en NixOS), vuelve a conectar el cable USB-C y acepta el aviso
en el visor.

Usa el APK y el tarball del PC de la **misma release**.

### Otros visores independientes (experimental — sin probar en hardware real)

**No** instales `snailxr-<versión>-quest.apk` en visores que no sean Meta (ni viceversa). A partir de
la siguiente release tras `v0.4.1`, GitHub Releases incluirá dos APKs experimentales firmados junto a
`-quest.apk`: **`snailxr-<versión>-pico.apk`** (PICO) y **`snailxr-<versión>-openxr-experimental.apk`**
(unificado para Android XR / Galaxy XR, HTC Vive Focus/XR Elite/Vision, Play For Dream MR, Steam Frame
vía Lepton y visores OpenXR genéricos). También puedes compilar cualquier target desde fuente:

```sh
tools/build_quest_apk.sh --release --headset <pico|openxr|androidxr|vive|yvr|generic|steamframe>
adb install -r apps/snail-quest/android/app/build/outputs/apk/snailxr-<target>.apk
```

- **PICO (Neo3 / PICO 4 / PICO 4 Pro / PICO 4 Ultra / Project Swan):** `--headset pico`
  (`pvr.app.type=vr`, mandos PICO + PICO Motion Trackers vía `XR_BD_body_tracking`). Activa el modo
  desarrollador en *Ajustes → General → Acerca de → pulsa 7 veces Versión de software → Desarrollador →
  Depuración USB*.
- **Android XR (Samsung Galaxy XR y visores Android XR):** `--headset androidxr`
  (`libopenxr.google.so`, `PROPERTY_XR_ACTIVITY_START_MODE=FULL_SPACE_UNMANAGED`, permiso en ejecución
  `android.permission.HAND_TRACKING`, Touch + `XR_KHR_generic_controller` + `XR_EXT_hand_tracking`).
- **HTC Vive independientes (Vive Focus 3 / Vive XR Elite / Vive Focus Vision):** `--headset vive`
  (`com.htc.intent.category.VRAPP`, `XR_HTC_vive_focus3_controller_interaction`).
- **Play For Dream MR / YVR 2:** `--headset yvr`
  (`com.yvr.intent.category.VR`, `XR_YVR_controller_interaction`).
- **Valve Steam Frame (vía Lepton) y otros visores OpenXR Android (Lynx R-1, Magic Leap 2):**
  `--headset steamframe` (alias de `generic`, genera `snailxr-generic.apk` con manifiesto limpio
  Khronos `IMMERSIVE_HMD` y `XR_KHR_generic_controller`). En Steam Frame, activa el modo desarrollador,
  abre *Lepton Development*, reenvía ADB (`adb forward tcp:5555 tcp:5555 && adb connect localhost:5555`)
  e instala el APK. Ten en cuenta que Steam Frame ya incluye Steam Link nativo de 6 GHz; un cliente
  nativo Linux ARM64 para SteamOS es una vía futura separada.
- **Visores PCVR por cable (PlayStation VR / PSVR2, Valve Index, Bigscreen Beyond):** No son
  compatibles con la arquitectura de streaming de SnailXR (no tienen SO ni decodificador propio; se
  conectan directo por DisplayPort/HDMI). En Linux usa **Monado** / **Envision** / **PSVR2-DriverKit**.

Consulta `apps/snail-quest/README.md#other-headsets-experimental-apks` para capacidades y
limitaciones de cada visor.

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
| No se ve el escritorio en VR | Comprueba `xdg-desktop-portal` + PipeWire (`xdg-desktop-portal-gnome`/`kde`/`hyprland`) para captura sin root, o instala DRM/KMS opcional con `--with-capture` y reinicia el servidor |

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
