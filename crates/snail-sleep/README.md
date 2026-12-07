# snail-sleep

Lógica del **modo sueño** de SnailXR. Es solo código de lógica, **sin dependencias** y sin E/S.
La usa el visor (`apps/snail-quest/src/sleep.rs`), y `FpsCap` también el servidor. Plan e
integración: [`docs/plans/SLEEP_MODE_PLAN.md`](../../docs/plans/SLEEP_MODE_PLAN.md).

El modo sueño es un perfil que, al activarse, **atenúa el visor, frena el juego y baja la
resolución** de forma gradual, y que **despierta al usuario con alarmas** a la hora que haya
elegido.

| Módulo | Contenido |
|---|---|
| `config` | `SleepConfig` (valores del usuario y validación), `SleepTargets` (lo que el host aplica) y los rangos: brillo 1–100 %, resolución objetivo **20–50 %** |
| `fps` | `FpsCap` y `FrameLimiter`: tope de FPS **solo para juegos VR** (`FrameSource::VrGame`). El monitor (`FrameSource::Desktop`) nunca se limita |
| `alarm` | `Alarm` (hora del día + días, o temporizador), `AlarmScheduler` (disparo, posponer, descartar) y `RingProfile` (volumen creciente) |
| `session` | `SleepSession`: la máquina de estados `Awake → FadingIn → Asleep → Ringing → Waking → Awake` que une todo |

## Cómo se usa

El anfitrión inyecta los dos relojes (monótono en ns y hora local de pared), llama a
`tick` más o menos una vez por segundo y aplica lo que devuelve.

```rust
use snail_sleep::*;

# fn main() -> Result<(), SleepError> {
let mut config = SleepConfig::default(); // brillo 10 %, tope 30 fps, resolución 30 %
config.alarms.push(Alarm::at(1, TimeOfDay::new(7, 30).unwrap(), Weekdays::EVERY_DAY));
let mut session = SleepSession::new(config)?;

// Lo que el usuario tiene ahora: se restaura al despertar.
let awake = SleepTargets {
    brightness_percent: 100,
    fps_cap: None,
    resolution_percent: 100,
};
let wall = WallClock { day_index: 20_791, minute_of_day: 23 * 60 };
session.enter(0, wall, awake);

let update = session.tick(1_000_000_000, wall);
assert_eq!(update.phase, SleepPhase::FadingIn);
// Aplicar update.targets.brightness_percent, el tope de FPS y la resolución;
// con update.pause_auto_drs a true, Auto-DRS debe quedarse en pausa.
# Ok(())
# }
```

## Decisiones

- **Tope de FPS solo para el juego.** `FrameLimiter::delay_before_frame` devuelve *cuánto
  esperar antes de empezar el siguiente frame* (no descarta frames: así la GPU no hace el
  trabajo). Para el escritorio devuelve siempre 0 y no guarda estado.
- **Resolución objetivo 20–50 %.** El pipeline llega a 20 % desde que la escala manual va de 20
  a 150 % (`snail_timing::MIN_RENDER_SCALE_MILLE`), así que se alcanza todo el rango. Una prueba
  avisa si `PIPELINE_FLOOR_PERCENT` y el suelo del pipeline se desincronizan.
- **Se puede cambiar en mitad de la noche.** `SleepSession::reconfigure` aplica los valores nuevos
  sin reiniciar la sesión; las alarmas que no cambian conservan su cuenta y sus pospuestas, y una
  nueva cuenta desde ese momento.
- **Solo baja, nunca sube.** Si el usuario ya tiene menos brillo, menos FPS o menos resolución
  que el perfil, se respetan sus valores.
- **Rampas suaves.** El brillo baja con *smoothstep*. El tope de FPS y la resolución cambian de
  golpe (cambiar la resolución reconfigura el codificador) cuando la atenuación llega al 75 %,
  con la pantalla ya oscura. Al sonar una alarma se restauran de inmediato y el brillo sube en
  `wake_ramp_ns`.
- **Las alarmas solo existen durante una sesión de sueño.** Una alarma de las 07:00 no suena en
  mitad de una partida normal. Armar a las 07:01 no hace sonar la de las 07:00. Si el visor
  estuvo suspendido y se pierde el minuto exacto, suena una vez al volver.
- **Posponer**: la pantalla vuelve a atenuarse en 10 s y la alarma suena otra vez tras
  `snooze_ns`, hasta `max_snoozes` veces. Si nadie responde en `max_ring_ns` se pospone sola; sin
  pospones, queda como `AlarmMissed` y se despierta el visor.
- El anfitrión pone el sonido (`RingState::volume_percent`) y los relojes; este crate no usa
  audio ni la hora del sistema.
