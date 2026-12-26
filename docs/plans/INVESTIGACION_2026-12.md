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
| E2 | Un ojo por motor de vídeo | Banco escrito; falta pasarlo sin juegos abiertos |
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

Tarda unos 20 s y hay que cerrar los juegos. Primer indicio, de 2 frames y con VRChat
abierto, así que no vale como resultado: los dos ojos juntos 15,8 ms, uno solo 8,1 y
los dos a la vez 8,0. Si se confirma, hay dos motores trabajando.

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
- Hace falta el Quest conectado, o la GPU libre: D1, E3, E4, E5.
- Hacen falta varias personas: I4. Son grandes y dependen de otras: I2, I3.
- S1 y S2 son de la rama de SSW, que ya tiene su propio trabajo.

`without_a_vr_app_a_desktop_session_streams_the_captured_monitor` (snail-server)
falla también en `main` @ `b93e6dd`.
