# spout-lab (SPT-0)

Spike de [`docs/plans/SPOUT_CAMERA_OBS_PLAN.md`](../../docs/plans/SPOUT_CAMERA_OBS_PLAN.md): comprobar
si se puede leer la salida Spout de un juego que ya corre en Proton **sin opciones de lanzamiento**
ni PipeWire, y cuánto cuesta copiarla a la CPU. Responde a las puertas G1, G2, G3 y G6 del plan.

Dos piezas:

- `receiver/`: un receptor Spout2 **de solo lectura** para Windows (`x86_64-pc-windows-gnu`), sin
  dependencias. Corre dentro del prefijo de Wine del juego.
- `spout-lab` (este crate, Linux): encuentra el juego, entra en su contenedor de Steam Runtime
  con `nsenter` (espacios de nombres de usuario y de montaje, sin root) y lanza ahí el receptor
  con el mismo Wine y el mismo entorno que el juego.

## Qué hace y qué no hace

El receptor se comporta como cualquier receptor Spout (OBS en Windows, `spout2pw`):

- lee la lista de emisores (`SpoutSenderNames`), el emisor activo y la descripción de 280 bytes
  del emisor elegido, con vistas de memoria **solo lectura**;
- con `grab`, abre la textura compartida en un dispositivo Direct3D 11 **propio** (DXVK), la copia
  a tres texturas *staging* en anillo, la lee a la CPU, mide y guarda el primer y el último frame
  en BMP; dura como mucho 120 s.

No abre el proceso del juego, no lee ni escribe su memoria, no inyecta nada, no escribe en la
memoria compartida de Spout ni toma sus mutex. Tampoco carga el overlay de Steam: el lanzador
quita del entorno `LD_PRELOAD`, `WINE_LD_PRELOAD`, las capas Vulkan del overlay y de fossilize, y
las variables de `spout2pw` y de EAC. Del juego solo lee `/proc/<pid>/cmdline` y
`/proc/<pid>/environ`, como `ps e`.

`build.rs` compila `receiver/check/abi_check.c` contra los encabezados de mingw-w64: si una
posición de método COM o un tamaño de estructura escritos a mano no coinciden, el receptor no
compila.

## Uso

Requiere `mingw-w64-gcc` y el target de Rust `x86_64-pc-windows-gnu`.

```sh
cd labs/spout-lab/receiver
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
  cargo build --release --target x86_64-pc-windows-gnu
cargo test                      # partes puras, en Linux

cd ../../..
cargo run -p spout-lab -- list                  # solo lista emisores
cargo run -p spout-lab -- grab --seconds 10     # copia, mide y guarda BMP
```

Opciones: `--appid 438100`, `--exe VRChat.exe`, `--sender NOMBRE`, `--seconds N`, `--fps N`,
`--receiver RUTA`, `--out DIR` (por defecto `~/.cache/snailxr/spout-lab/<hora unix>`, con
`report.txt`, `frame-first.bmp` y `frame-last.bmp`).

Al terminar, el lanzador avisa si queda algún proceso nuevo en el prefijo (G6). Solo detiene al
propio receptor, y solo si supera su tiempo límite.

## Resultados (2026-12-12)

PC del dueño: Arc A750, VRChat con `proton-rtsp-11.0-20260609-1`, cámara de VRChat con salida Spout
a 1920×1080. VRChat se lanzó con `spout2pw`, cuyo receptor seguía activo: los dos conviven.

| Puerta | Resultado |
|---|---|
| G1 ver el emisor desde fuera | **Sí.** `VRCSender1`, 1920×1080, `R8G8B8A8_UNORM`, descripción `VRChat.exe`. |
| G2 abrir la textura, frame correcto | **Sí.** `OpenSharedResource` en DXVK; colores, orientación y texto correctos; imagen viva (506 frames distintos en 20 s). |
| G3 coste | Copia a RAM: media 2,2–2,4 ms, p95 3,0–3,6 ms, máx. 4,5 ms por frame de 8,3 MB; ~500 MB/s a 60 fps, ~14 % de un núcleo. Encargar la copia en GPU y esperarla: < 0,02 ms. **Falta** medir la pérdida de FPS de VRChat. |
| G4 anillo en `/dev/shm` | Sin probar (SPT-3). |
| G5 otras versiones de Proton | Solo `proton-rtsp` 11. |
| G6 limpieza | **Sí.** Ningún proceso nuevo en el prefijo tras cada ejecución; VRChat siguió en marcha. |

Tres ejecuciones (`list`, `grab` de 10 s y de 20 s) sin ninguna reacción de Easy Anti-Cheat. Eso
no demuestra que sea seguro: solo que no hubo señal inmediata.
