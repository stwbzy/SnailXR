# Investigación técnica, diciembre de 2026

Resultados de las propuestas que se pueden comprobar sin medir dentro de VRChat.
Rama `feat/investigacion-sin-vrchat`, sobre `main` @ `b93e6dd`. Nada instalado.

| Id | Qué | Estado |
| --- | --- | --- |
| I1 | Realce sin halos y color fino de fábrica | Integrado (estaba en `fix/color-sin-halos`) |
| N4 | Redes malas que se repiten igual | Hecho: `network-lab link` |
| N3 | Reenviar en vez de duplicar | Reenvío sí, bajar la paridad no |
| N2 | Notar la congestión antes de perder | Hecho, con el bitrate automático encendido |
| P1 | Medir hasta la pantalla | Hecho, protocolo v0.31 (APK y servidor) |
| D2 | HEVC con el decoder de baja latencia | Hecho, sin probar en el visor |
| E1 | Prioridad en la GPU | Solo medición (`vk_wall`) y opción apagada |
| E2 | Un ojo por motor de vídeo | Medido: 5,9 → 3,3 ms en el PC, sin juego abierto |
| D1 | Un decoder por ojo en el visor | Medido: no gana nada; solo sirve para permitir E2 |
| E4 | Recuperarse sin keyframe | Demostrado en banco con AV1, PC y visor; falta llevarlo a la app |
| E3 | Enviar por franjas | Aparcado: el decoder del visor no anuncia que acepte frames a trozos |
| E5 | Más calidad en el centro | En pausa: mejora el centro, pero codificar tarda unos 4 ms más |
| E6 | Frames de tamaño más parejo | Pendiente, sin medir nada |
| M1 | Manos adelantadas | Hecho, apagado (`SNAILXR_HAND_PREDICT_MS=28`) |

## N3 · Reenvío frente a paridad

Ensamblador real del visor, 1440 frames, tres semillas. «Roturas»: veces que el
decoder pierde la referencia. Las redes son modelos, no grabaciones de radio.

| Red, kB por frame | Paridad (hoy) | Paridad y reenvío | Reenvío con 1 % de paridad |
| --- | --- | --- | --- |
| 1 % suelto, 85 | 43 | **0** | 1 |
| 1 % suelto, 165 | 124 | **2** | 7 |
| Ráfagas, 85 | 56 | **42** | 53 |
| Ráfagas, 165 | 64 | **45** | 74 |
| Lejos del router, 85 | 112 | **48** | igual (RTT de más de 4 ms) |

Bajar la paridad ahorra un 4 % de datos y empeora las ráfagas: descartado. El
reenvío no cuesta nada en una red limpia. Un frame reparado llega unos 3 ms más
tarde. `SNAILXR_FAST_NACK=1` sigue siendo opcional hasta probarlo en el visor.

## N2 · Red llena

El visor ya informa de cuánto tardan en llegar los paquetes de un frame. Si el p95
pasa del 80 % del tiempo entre frames, el bitrate baja a lo que cabe. En 5516
líneas de una noche con red limpia se quedó por debajo del 72 % en el 99,9 % de
los casos (máximo 87 %). Simulación de 30 s, de 300 a 45 Mbps durante 4 s de cada 10:

| Mbps pedidos | Tarde o perdidos, solo pérdidas | Con llegada | Mbps medios |
| --- | --- | --- | --- |
| 54 | 613 de 2160 | **230** | 40,4 → 39,5 |
| 97 | 655 | **482** | 46,6 → 46,0 |

## P1 · Leer la medida

`TELEM` añade `wait` (decodificado → elegido) y `disp` (elegido → pantalla).
`e2e` no cambia de significado; `e2e + disp` es el camino entero. `wait` incluye la
conversión de la imagen en la GPU del visor (`ahb`).

## E1 · Prioridad

Sin `CAP_SYS_NICE` el driver responde `ERROR_NOT_PERMITTED` y se usa la cola normal.
`vk_wall − vk` dice cuánto se espera al juego o el turno en la GPU: con ese número
se sabe si merece la pena pedir el permiso al instalar.

## E2 · Dos motores

```sh
cargo run --release -p snail-gpu --example dual_engine_bench -- av1 55
```

Tarda unos 20 s y hay que cerrar los juegos. Medido el 27-12-2026 en la A750, AV1,
1600x1792 por ojo, 55 Mbps en total, 360 frames por caso y dos pasadas:

| Caso | p50 | p95 |
| --- | --- | --- |
| Los dos ojos en una imagen (hoy) | 5,91 / 5,95 ms | 6,35 / 6,32 ms |
| Un ojo solo | 3,20 / 3,16 ms | 3,64 / 3,43 ms |
| Los dos ojos a la vez, uno por motor | 3,31 / 3,28 ms | 4,57 / 3,54 ms |

Los dos motores trabajan a la vez y se ahorran unos 2,6 ms. Falta saber cuánto queda
con un juego cargando la GPU: el banco no lo mide.

## D1 · Dos decoders en el visor

```sh
python3 tools/video_quality/decode_bench.py encode snow.rgb streams --codecs av1 --mbps 40,70,110 --eyes
python3 tools/video_quality/decode_bench.py run streams --rounds 3
```

Quest 3S, `c2.qti.av1.decoder.low_latency`, 72 fps, 432 frames por caso, ninguno
perdido. Tiempo hasta tener decodificado el frame (con dos ojos, el último), p50 / p95:

| kB por frame (dos ojos) | Un decoder, dos ojos (hoy) | Dos decoders | Un ojo solo |
| --- | --- | --- | --- |
| 81 | 5,27 / 5,59 ms | 5,75 / 6,55 ms | 4,66 / 4,95 ms |
| 140 | 7,69 / 8,78 ms | 7,60 / 8,58 ms | 4,74 / 5,56 ms |
| 229 | 8,89 / 9,28 ms | 9,15 / 10,07 ms | 5,37 / 5,74 ms |

Dos decoders tardan casi lo mismo que uno (entre −0,1 y +0,5 ms) y bastante más que
un ojo solo: parece que se reparten el mismo hardware. D1 no se hace por sí mismo.

Junto con E2 la cuenta sí sale: unos 2,6 ms menos en el PC y hasta 0,5 ms más en el
visor, unos 2 ms menos en total. Es una suma de dos bancos, no una medida del camino
entero. Antes de tocar el protocolo hay que pasar el banco de E2 con un juego abierto.

## E4 · Recuperarse sin keyframe

```sh
python3 tools/video_quality/scene.py fast.rgb 40 2.4
python3 tools/video_quality/recovery_bench.py fast.rgb out --quest
```

Hoy cada frame AV1 ocupa las ocho referencias del decoder: si uno se pierde no queda
ninguna buena y hace falta un keyframe. Con `SNAILXR_ENC_REF_HISTORY=1` (de serie desde RED-5) el encoder
guarda los ocho últimos y codifica desde el último que llegó. AV1, 55 Mbps, 110 frames,
nieve en movimiento; kB del frame que recupera:

| Frames hasta recuperar | Con keyframe (hoy) | Con referencia antigua |
| --- | --- | --- |
| 4 | 470 | **147** |
| 4 | 259 | **118** |
| 6 | 259 | **115** |
| 8 | 346 | 430, keyframe: ya no guarda el bueno |

Un frame normal pesa 110 kB. Lo que llega se decodifica con los mismos píxeles que sin
pérdidas, en el PC (dav1d, 88 de 88) y en el Quest 3S (96 de 96, sin la pérdida de 8).
Decodificar un frame normal pasa de 5,82 a 6,01 ms, menos que la variación entre rondas
(de 5,6 a 6,2). Los kilobytes se pueden comparar solo dentro de una fila: tras un
keyframe el control de bitrate aprieta los frames siguientes.

En la app no hace nada todavía. `KeyframeRequest` ya lleva `last_good_frame`; faltan una
marca en el frame que diga desde cuál se recupera (protocolo nuevo, APK y servidor), que
el visor la acepte en `ChainRecoveryState` y que el servidor llame a `recover_from`. Con
una red sin pérdidas no se nota: ayuda a quien tenga peor Wi-Fi. Solo AV1 por VA-API.

## E3 · Franjas

`c2.qti.av1.decoder.low_latency` y el de HEVC anuncian `adaptive-playback` y
`low-latency`, pero no `partial-frame`, en `media_codecs.xml` del Quest 3S. No se ha
probado a la fuerza. Con D1 (dos decoders no ganan tiempo) no queda un camino claro.

## E5 · Más calidad en el centro (en pausa)

`SNAILXR_ENC_CENTER_BOOST=1..12`, apagado: en HEVC el tercio central de cada ojo se
codifica con esos pasos de QP menos, y la mitad central con la mitad de pasos. AV1 no
tiene zonas en este driver. A750, 3200x1792, 55 Mbps, nieve; PSNR en dB:

| Caso | kB | Codificar p50 | Imagen entera | Tercio central |
| --- | --- | --- | --- | --- |
| AV1 (hoy) | 97 | 5,8 ms | 29,81 | 31,68 |
| HEVC | 97 | 6,0 ms | 29,74 | 31,75 |
| HEVC, refuerzo 4 | 100 | 10,0 ms | 30,22 | 33,29 |
| HEVC, refuerzo 8 | 99 | 10,0 ms | 29,82 | 34,15 |

En una toma real de VR (2144x1072, 22 Mbps) pasa lo mismo: +0,9 y +1,7 dB en el centro
y de 2,8 a 4,1 ms. El coste aparece con cualquier refuerzo (9,9 ms con 1). CBR no lo
quita, y el nivel de calidad 7 lo deja en 8,2 ms, pero pierde casi toda la mejora.
Tal como está no compensa. Falta mirar si el driver tiene un camino sin ese coste, como
un mapa de QP por bloque, y hacer una prueba a ciegas.

## E6 · Tamaño más parejo (pendiente)

Solo se ha leído el código: `FrameBudget` reparte según los fps del juego, no según lo
difícil que sea el frame. Primer paso: una pasada con los tamaños ya conocidos,
ajustando el bitrate de cada frame (`vq_bench` admite el calendario). Si ni así el p95
baja de 1,3 veces la mediana, se descarta.

## M1 · Manos

23 grabaciones de movimiento real, 545.000 muestras. Error medio de una mano a más
de 0,5 m/s:

| Adelanto | Hoy | Con ganancia 0,8 |
| --- | --- | --- |
| 14 ms | 11,9 mm | 3,0 mm |
| 28 ms | 23,6 mm | 6,1 mm |
| 42 ms | 35,3 mm | 9,6 mm |

Al frenar en seco se pasa unos 4 cm con 28 ms (hoy se queda 1 cm corta). La
velocidad de la prueba sale de las posiciones; la app usa la que envía el visor.
Con SSW activo no hace nada, porque el visor ya lleva las manos a su sitio.

## Lo que queda fuera

- Hace falta medir en VRChat o verlo en el visor: P2, P3, P4, P5, N1, S3.
- Se pueden hacer sin VRChat, con el Quest conectado o la GPU libre: E6 y lo que falta de E5.
- Hacen falta varias personas: I4. Son grandes y dependen de otras: I2, I3.
- S1 y S2 son de la rama de SSW, que ya tiene su propio trabajo.

`without_a_vr_app_a_desktop_session_streams_the_captured_monitor` (snail-server)
falla también en `main` @ `b93e6dd`.
