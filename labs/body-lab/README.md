# body-lab

Banco de pruebas de `snail-body`: pasa escenarios sintéticos o grabaciones
reales por el estimador y mide la estabilidad.

```sh
cargo run -p body-lab --release -- list
cargo run -p body-lab --release -- run all --out /tmp/body
cargo run -p body-lab --release -- replay sesion.rec --out /tmp/body
cargo run -p body-lab --release -- export walk_circle walk.rec
cargo run -p body-lab --release -- gait --gait hybrid
```

Métricas por escenario: pasos, deslizamiento de un pie plantado (debe ser
0), salto máximo por frame de cada tracker, frames con los dos pies en el
aire o cruzados, valores no finitos, posturas vistas y coste por update.

Con `--out` escribe `<nombre>.csv` (posición de cada tracker por frame) y
`<nombre>.ppm`, una tira de imágenes cada `--every` segundos: vista lateral
arriba (delante = derecha), cenital abajo; pies verdes plantados, naranjas en
el aire; la barra de color indica la postura (azul de pie, amarillo
agachado, morado sentado, rojo tumbado). `magick x.ppm x.png` para verla.

`gait` mide si el cuerpo camina y se sienta como una persona: cadencia frente
a la humana, altura y giro del pie en el vuelo, doble apoyo, rebote de la
cadera, alcance de la pierna, pasos repetidos o tardíos; y al sentarse,
velocidad de la cadera, inclinación del tronco y cuánto se mueve la cadera ya
sentada. Con `--out` guarda también el CSV de cada paseo.

Para comparar con movimiento humano capturado (no incluido en el repositorio),
`tools/bvh2rec.py` convierte un BVH en una grabación con la verdad al lado y
`tools/compare.py` mide el error de cadera, rodillas y tobillos.

Las grabaciones usan el formato de `snail_body::recording` (texto, una
muestra por línea; las líneas `#!` son eventos: ajustes, calibración, suelo,
pies). El servidor graba sesiones reales con `body record [fichero]` y
`body record stop` por stdin; `replay` aplica sus eventos igual que en vivo
y `--trackers` sustituye el conjunto grabado. Un cambio de revisión
(recalibrar, suelo, ajustes) recoloca el cuerpo a propósito y no cuenta
como deslizamiento ni salto.

`tests/gait.rs` pone límites a esas medidas en todas las direcciones, y a la
secuencia caminar, dar media vuelta, sentarse, levantarse y caminar.

`tests/hinge.rs` comprueba que inclinarse hacia delante no da pasos y que
caminar mirando al suelo sí, sin saltos.

`tests/soak.rs` simula 30 min de sesión (quieto, caminar, girar, agacharse,
inclinarse, mandos y casco perdidos) y comprueba que no hay pasos estando
quieto, ni saltos, ni deriva del cuerpo respecto a la cabeza.

`tests/scenarios.rs` comprueba en cada escenario marcado como `gated` que
los pies plantados no se deslizan, que no hay saltos, ni los dos pies en el
aire, ni pies cruzados, y el comportamiento esperado (pasos, posturas).
