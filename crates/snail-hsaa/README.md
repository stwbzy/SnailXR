# snail-hsaa

**HSAA — Helix Snail Anti-Aliasing**: el reescalador temporal propio de SnailXR
([plan](../../docs/plans/HSAA_PLAN.md)). Corre en el PC, antes del codificador, y no necesita
nada del juego: ni profundidad ni vectores de movimiento del motor.

Escrito desde cero en Rust (decisión 3 del plan): no contiene ni traduce código de FSR,
SGSR, ALVR ni de otros reescaladores. Solo usa ideas generales y públicas sobre
anti-aliasing temporal (acumulación con jitter, recorte por vecindad en YCoCg).

Este crate es la **referencia en CPU** y guarda el estado (historial, vistas, parámetros por
cuadro). La matemática por píxel está en [`snail-hsaa-kernel`](../snail-hsaa-kernel), un crate
`no_std` que el kernel de GPU (`tools/hsaa-shader`, compilado con rust-gpu) usa tal cual: CPU
y GPU ejecutan la misma función `reconstruct`, que redondea su resultado a media precisión
(el formato `rgba16f` en que la GPU guarda salida e historial), así que ambos acumulan igual.
`snail_gpu::GpuHsaa` corre ese kernel y una prueba lo compara cuadro a cuadro con [`Hsaa`]; en
el stream (`resample hsaa`) lo corre `snail-gpu` antes de componer. Solo depende de `snail-ssw` (para `Quat`,
`EyeIntrinsics` y `MotionField`) y de `snail-hsaa-kernel`.

| Módulo | Contenido |
|---|---|
| `jitter` | Secuencia Halton(2,3) de N fases, ≤ ½ px de render. Dos formas de aplicarla desde nuestro runtime OpenVR: desplazar el frustum (`jitter_tangents`) o rotar la pose una fracción de píxel (`jitter_rotation`). `angular_amplitude_deg` para comprobar que es imperceptible |
| `view` | `EyeView` (orientación + frustum) y `ViewMap`: dónde cae un píxel de una vista en otra, solo por rotación |
| `motion` | `MotionGrid`: movimiento de escena por bloque en píxeles de salida, desde un `MotionField` de SSW |
| `accumulate` | `Hsaa`: reconstrucción por ojo — muestras de render situadas con la vista real, historial reproyectado, recorte en YCoCg con pérdida de peso, media ponderada con tope. `frame_params`: los parámetros de un cuadro, los mismos que recibe la GPU; `view_params`, lo mismo a partir de las vistas (el stream no tiene la imagen en CPU) |
| `metrics` | PSNR, error medio de luma y parpadeo temporal frente a una referencia |
| `image`, `color` | Imagen RGB `f32`, filtros bilineal y Catmull-Rom acotado, YCoCg |

## Contrato de entrada

- `FrameInput::render_view` es la orientación y el frustum **con los que el juego
  renderizó**, jitter incluido. Con `jitter_rotation`, `head * q_jitter`; con
  `jitter_tangents`, el frustum desplazado.
- `FrameInput::output_view` es la pose **sin** jitter, al tamaño de salida: la misma que
  reciben SSW y el visor.
- Los cuadros sintetizados por SSW no deben entrar: o no se procesan, o se marcan con
  `reset`.

Banco sintético: `cargo run --release -p hsaa-lab -- --help`.
