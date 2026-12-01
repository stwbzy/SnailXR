# body-lab

Banco de pruebas de `snail-body`: pasa escenarios sintéticos o grabaciones
reales por el estimador y mide la estabilidad.

```sh
cargo run -p body-lab --release -- list
cargo run -p body-lab --release -- run all --out /tmp/body
cargo run -p body-lab --release -- replay sesion.rec --out /tmp/body
cargo run -p body-lab --release -- export walk_circle walk.rec
```

Métricas por escenario: pasos, deslizamiento de un pie plantado (debe ser
0), salto máximo por frame de cada tracker, frames con los dos pies en el
aire o cruzados, valores no finitos, posturas vistas y coste por update.

Con `--out` escribe `<nombre>.csv` (posición de cada tracker por frame) y
`<nombre>.ppm`, una tira de imágenes cada `--every` segundos: vista lateral
arriba (delante = derecha), cenital abajo; pies verdes plantados, naranjas en
el aire; la barra de color indica la postura (azul de pie, amarillo
agachado, morado sentado, rojo tumbado). `magick x.ppm x.png` para verla.

Las grabaciones usan el formato de `snail_body::recording` (texto, una
muestra por línea; las líneas `#!` son eventos: ajustes, calibración, suelo,
pies). El servidor graba sesiones reales con `body record [fichero]` y
`body record stop` por stdin; `replay` aplica sus eventos igual que en vivo
y `--trackers` sustituye el conjunto grabado. Un cambio de revisión
(recalibrar, suelo, ajustes) recoloca el cuerpo a propósito y no cuenta
como deslizamiento ni salto.

`tests/hinge.rs` comprueba que inclinarse hacia delante no da pasos y que
caminar mirando al suelo sí, sin saltos.

`tests/soak.rs` simula 30 min de sesión (quieto, caminar, girar, agacharse,
inclinarse, mandos y casco perdidos) y comprueba que no hay pasos estando
quieto, ni saltos, ni deriva del cuerpo respecto a la cabeza.

`tests/scenarios.rs` comprueba en cada escenario marcado como `gated` que
los pies plantados no se deslizan, que no hay saltos, ni los dos pies en el
aire, ni pies cruzados, y el comportamiento esperado (pasos, posturas).
