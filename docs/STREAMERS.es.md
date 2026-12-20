# Streamers: clips y espejo para OBS

*[English](STREAMERS.md)*

Guía de uso ([RFC-0010](rfcs/RFC-0010-STREAMERS-CLIPS-AND-OBS-MIRROR.md)). Todo está **desactivado** hasta que lo activas.

## Clips (replay buffer)

1. En el visor, abre el menú (mantén el joystick derecho), pulsa la burbuja **Streamers** de la columna y activa
   **Guardar clips**.
2. Elige la **duración**, de 10 s a 5 min. Se recomiendan **30 s**. Debajo del nombre
   verás cuánta memoria del PC usa (unos 80 MB para 30 s en calidad Alta).
3. Para guardar, tienes tres opciones:
   - El botón **Guardar clip** de la misma página.
   - La gota **Clip** del reloj, que aparece mientras los clips están activos.
   - En el PC: `snail-server ctl clip save`, que puedes asignar a una tecla de Hyprland, por
     ejemplo `bind = SUPER, F9, exec, snail-server ctl clip save`.
4. Los clips se guardan en `~/Vídeos/SnailXR/SnailXR_AAAA-MM-DD_HH-MM-SS.mp4`: vídeo más audio
   del juego en AAC, si `ffmpeg` está instalado. Sin ffmpeg quedan en `.mov` con audio PCM.

**Opciones:**
- **Calidad:** Normal 12, Alta 20 o Máx 35 Mbps a 1080p60.
- **Codec:** H.264 (máxima compatibilidad), HEVC o AV1 (mejor calidad al mismo bitrate, lo que
  permite usar calidad Normal para archivos más pequeños). En el visor solo se activan los que tu
  GPU puede codificar.
- **Incluir mi voz:** añade el micrófono del visor como segunda pista de audio.

**Qué graba:** el ojo izquierdo del juego con la **cámara estable**. Quita el temblor de la cabeza
y nivela el horizonte, pero sigue los giros rápidos. En modo escritorio se pausa a propósito, para
que nunca salga tu monitor. Los menús de SnailXR nunca aparecen.

Desde stdin de `snail-server serve` también tienes:
- `clips on|off`
- `mirror on|off`
- `clip 30` (la duración en segundos)
- `clip save`
- `set clip_codec av1`
- `save` (deja los ajustes en `server.conf`)

## Espejo para OBS

1. Instala el plugin: en SnailXR Server, «Este PC» → **Instalar plugin de OBS** (o
   `snailxr-hub obs install`). Funciona con OBS nativo y con Flatpak, sin root ni compilador: el
   release trae el plugin ya compilado. Desde el repositorio también sirve
   `tools/install_obs_plugin.sh`, que lo compila.
2. Reinicia OBS y añade la fuente: Fuentes → + → **SnailXR (vista VR)** (o **SnailXR (VR view)** si
   OBS está en inglés).
3. En Streamers, página **OBS**, activa **Espejo para OBS**. Cuando OBS se conecte verás «OBS
   conectado» y los fps en la última fila.

Solo OBS ve la imagen: no se abre ninguna ventana ni se crea ningún dispositivo de cámara o nodo
de PipeWire. Para el audio, añade en OBS el monitor del sink `snailXR (Audio)`.

## Cámara de VRChat en OBS

El mismo plugin trae una segunda fuente, **Cámara de VRChat (SnailXR)** (**VRChat camera
(SnailXR)** en inglés). Muestra la cámara de VRChat sin parámetros de lanzamiento, sin PipeWire y
sin el visor: basta con VRChat en Steam (Proton), sea Steam nativo o el Flatpak de Flathub.

1. Instala el plugin como arriba. El botón también deja listo el puente de la cámara: dos unidades
   de usuario de systemd, `snail-spout.socket` y `snail-spout.service`.
2. Reinicia OBS y añade la fuente **Cámara de VRChat (SnailXR)**.
3. En VRChat, abre la cámara y activa **Spout** en sus opciones.

Solo hay algo en marcha mientras OBS muestra la fuente. Al mostrarla, systemd arranca
`snail-spout-bridge`, que lanza un receptor Spout junto al juego. Al ocultarla, la fuente se
desconecta a los 3 s y el receptor se cierra. Un minuto después también sale el puente. El
receptor solo lee la textura que VRChat comparte por Spout: no abre el proceso del juego, no lee su
memoria y no inyecta nada.

Con Steam Flatpak el puente copia el receptor a
`~/.var/app/com.valvesoftware.Steam/.cache/snailxr/spout/`, porque ese Steam no ve tu carpeta
personal. El anillo de imágenes queda en el `/dev/shm` propio del Flatpak. No hay que dar permisos
extra con `flatpak override`.

Las propiedades de la fuente dejan elegir el emisor Spout, las imágenes por segundo, la
transparencia y voltear la imagen. Su línea de estado dice qué falta.

- **Ver qué pasa:** `journalctl --user -u snail-spout -f`.
- **Sin systemd:** arranca el puente a mano con
  `~/.local/share/snailxr/current/bin/snail-spout-bridge serve`.
- **Quitarlo:** «Quitar» en el mismo sitio (o `snailxr-hub obs uninstall`) borra el plugin y las
  unidades. El desinstalador de SnailXR también lo quita.

**Diagnóstico sin OBS** (compilado al ejecutar `tools/install_obs_plugin.sh` o `integrations/obs-snailxr/build.sh`):
`integrations/obs-snailxr/build/snailxr-mirror-probe --frames 60` muestra la configuración y los
fps.
