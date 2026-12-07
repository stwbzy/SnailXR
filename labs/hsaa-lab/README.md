# hsaa-lab

Banco fuera de línea de HSAA ([plan](../../docs/plans/HSAA_PLAN.md), etapas HSAA-0 y HSAA-2).
Renderiza una escena sintética como lo haría el juego (a la escala reducida y, para HSAA,
con nuestro jitter), la reescala con cada método y la puntúa contra un render
supermuestreado a la resolución de salida.

```sh
cargo run --release -p hsaa-lab -- --help
cargo run --release -p hsaa-lab -- --size 384 --frames 96 --warmup 32
cargo run --release -p hsaa-lab -- --scene texto --scales 35 --dump /tmp/hsaa   # PPM del último cuadro
```

- **Escenas:** `texto` (pared tipo carta optométrica con glifos de 5 a 28 px, líneas de 1–2 px,
  tablero de 2 px y valla diagonal; cabeza de pie con balanceo de ±0.15°), `giro` (la misma
  pared con giro de 20°/s) y `objeto` (un disco texturizado cruzando a 3 px/cuadro).
- **Métodos:** `bilinear`, `lanczos+cas` (la fórmula de `cas_upscale.comp`, nitidez 0.8) y `hsaa`.
- **Métricas:** PSNR frente a la referencia y parpadeo temporal (cuánto cambia la salida entre
  cuadros más allá de lo que cambia la referencia). En `objeto`, además, el PSNR de la zona
  del disco y de su estela.
- `--motion ideal` da a HSAA los vectores exactos del disco y una rejilla quieta en el
  resto, como haría SSW; `--motion none` lo deja sin vectores.

Es una escena sintética, no el juego: sirve para comparar métodos y elegir parámetros. La
puerta de éxito del plan se mide después con capturas reales de VRChat.

## Banco real de VRChat + post-AV1 8 Mbps (Fase 5 / HSAA-0)

> Nota: usa un directorio en disco (p. ej. `~/Videos/snailxr-hsaa/...`) en lugar de `/tmp` si `/tmp` está montado en `tmpfs` (RAM), porque 64 cuadros `3200×1792` RGB24 ocupan ~1.1 GB.

1. Capturar una secuencia cruda de VRChat desde el servidor (en ejecución o al arranque):

```sh
snail-server ctl hsaa-record ~/Videos/snailxr-hsaa/vrc-100 5 2   # 5 s, esperando 2 s tras empezar
# o en un servidor nuevo sin Auto-DRS:
snail-server serve --no-auto-drs --scale 100 --hsaa-record ~/Videos/snailxr-hsaa/vrc-100 --hsaa-record-seconds 5
```

2. Evaluar con la GPU real y el codificador VA-API AV1 a 8 Mbps (`--gate` comprueba la puerta §6):

```sh
# Si la captura está al 100 % (con verdad de referencia):
cargo run --release -p hsaa-lab -- bench ~/Videos/snailxr-hsaa/vrc-100 --scales 20,35,50 --codec av1 --bitrate-mbps 8 --jitter off --gate

# Reproduciendo una captura sub-100 % real tal cual (con su propio jitter grabado):
cargo run --release -p hsaa-lab -- bench ~/Videos/snailxr-hsaa/vrc-35 --native --codec av1 --bitrate-mbps 8 --dump ~/Videos/snailxr-hsaa/cmp --gate
```

3. Exportar secuencias sintéticas en formato `snailxr-hsaa-recording 1` para pruebas reproducibles en GPU+AV1:

```sh
cargo run --release -p hsaa-lab -- export texto ~/Videos/snailxr-hsaa/exp-texto --width 1600 --height 1792 --frames 64
cargo run --release -p hsaa-lab -- bench ~/Videos/snailxr-hsaa/exp-texto --scales 20,35,50 --codec av1 --bitrate-mbps 8 --gate
```
