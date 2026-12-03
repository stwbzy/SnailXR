# SnailXR SSW — Análisis de Prueba de Estrés a 64 W (VRChat) y Especificación de Correcciones para Claude

> **Contexto de la prueba:** Captura en **VRChat** (`taktie's Gun Dynamics 【FULL RELEASE】`, clip de 10 s) forzando el límite de potencia de la GPU del PC a **64 W** para provocar un cuello de botella extremo, observar hasta dónde llega **Synchronous SpaceWarp (SSW)** activado y documentar exactamente cómo y por qué se rompe.

---

## 1. Resumen de lo observado en la prueba (64 W en VRChat)

1. **Escenario:** El usuario está frente a un menú flotante de VRChat (fondo *teal* oscuro con texto fino, botones `New Instance`, `Clear Preload`, `Edit Favorite`, `Make Home`, `View On Website`, `Join`, `#39261`, `18 / 32`) moviendo ambos punteros láser cian de los mandos VR de un botón a otro.
2. **Condición de estrés:** GPU limitada a **64 W** → tiempos de frame muy altos e inestables (caídas por debajo de la mitad del refresco, picos > 33–100 ms).
3. **Síntomas de ruptura de SSW:**
   - **Alternancia brusca entre síntesis y repetición (`smooth -> snap/judder`):** cuando falta más de 1 frame real consecutivo, el primer refresco sintetiza y los siguientes se congelan/repiten sin warp.
   - **Desactivación silenciosa en tirones largos (> 100 ms):** los frames con intervalo > 100 ms no generan campo de movimiento.
   - **Escalada adaptativa bloqueada:** los tirones de GPU de 64 W se confunden con "carga de mundo" (`window_loading`) y no activan/mantienen `LockedHalf`.
   - **Distorsión tipo goma (*rubber-sheeting*) y *ghosting* en UI y punteros láser:** bloques de 16×16 / 32×32 arrastran texto estático del menú o dejan doble imagen en los bordes descubiertos.

---

## 2. Causas raíz exactas en el código actual (`SnailXR_PCVRbuild01`)

### 2.1. Corte duro de extrapolación en `r > 1.02` (`Repeat` en lugar de degradación suave)
- **Archivo:** `crates/snail-ssw/src/decision.rs` (líneas 129–184)
- **Comportamiento actual:**
  ```rust
  const RATIO_EPSILON: f64 = 0.02;
  // extrapolation_ratio(display_ns, render_ns, interval_ns)
  (r <= 1.0 + RATIO_EPSILON).then_some(r.min(1.0) as f32)
  ```
  Si el PC cae por debajo de `refresh / 2` (ej. < 45 FPS en 90 Hz) o sufre un tirón de 2+ refrescos, solo el primer refresco faltante obtiene `Decision::Synthesize`. Todos los refrescos siguientes superan `1.02` y caen en `Decision::Repeat(SkipReason::Ratio)` (ATW puro sin warp), produciendo saltos visibles.
- **Factor agravante en visor:** `apps/snail-quest/src/ssw.rs` (líneas 582–608) usa `first_display_ns` (tiempo de primera presentación en el visor) como `render_pose_time_ns`, lo que reduce aún más el margen antes de superar `1.02` si hubo jitter de red/decodificación.

### 2.2. Pérdida total de campo cuando `source_interval_ns > 100 ms` (< 10 FPS)
- **Archivos:**
  - `crates/snail-protocol/src/wire.rs` (líneas 168–171): `MIN_MOTION_SOURCE_INTERVAL_NS = 1_000_000` (1 ms), `MAX_MOTION_SOURCE_INTERVAL_NS = 100_000_000` (100 ms).
  - `apps/snail-server/src/ssw_send.rs` (líneas 319–324): `build_field()` descarta el campo con `Err(SswSkip::Interval)` si el delta entre frames supera 100 ms.
- **Impacto:** En tirones severos a 64 W (> 100 ms), el visor recibe el frame nuevo sin campo de movimiento y reporta `skip_no_field` justo cuando más necesita SSW.

### 2.3. `SswPacing` confunde tirones de GPU con carga de mundo (`window_loading`)
- **Archivo:** `apps/snail-server/src/ssw_pacing.rs` (líneas 124–127)
- **Comportamiento actual:**
  ```rust
  if inter_frame_gap_ns.is_some_and(|gap| gap > budget * 3 * u64::from(self.divisor)) {
      self.window_loading = true;
  }
  ```
- **Impacto:** A 90 Hz (`budget ≈ 11.11 ms`), cualquier gap > `33.3 ms` (en `Full`) o > `66.6 ms` (en `LockedHalf`) marca toda la ventana de 30 refrescos como `loading = true`. `PacingController::on_window` ignora las ventanas con `loading == true`, impidiendo que el modo `Adaptive` baje a `LockedHalf` o se mantenga en él bajo estrangulamiento sostenido de GPU.

### 2.4. Saturación del estimador y falsos `SCENE_CUT` con intervalos largos
- **Archivo:** `crates/snail-ssw/src/estimate.rs` (líneas 79–102)
- **Valores actuales:** `block_px: 16`, `quant: 2`, `plane_scale: 2`, `levels: 3`, `coarse_search_radius: 4`, `scene_cut_residual: 30.0`, `scene_cut_relative: 0.4`, `scene_cut_floor: 8.0`.
- **Impacto:** Los vectores en wire son `i8` con `quant = 2` (rango máximo duro de **±63.5 px codificados** por intervalo). Con intervalos largos (33–100 ms a 64 W), movimientos rápidos de manos/punteros o cámara superan el radio de búsqueda o saturan `i8`, elevando el residual y disparando `SCENE_CUT` (`SkipReason::SceneCut`), que apaga la síntesis por completo.

### 2.5. Artefactos de *mesh-warp* en UI de alto contraste y punteros láser finos
- **Archivos:**
  - `crates/snail-openxr-client/shaders/ssw_warp.vert` (líneas 35–73)
  - `crates/snail-ssw/src/warp.rs` (líneas 27–74)
- **Comportamiento actual:**
  1. Cada esquina promedia los 4 bloques adyacentes con `confidence > 0`. Un puntero láser cian fino (de pocos píxeles de ancho) dentro de un bloque de 16×16 (o 32×32 cuando `coarsened > 0`) o bien no domina el SAD del bloque (dejando el láser congelado/duplicado) o arrastra los bloques vecinos del menú de VRChat (texto ondulado/gomoso).
  2. La clave de profundidad usa `depth = MESH_FAR * (1.0 - clamp(length(mv) / 256.0, 0.0, 0.99))` (lo que se mueve más rápido va delante).
  3. Las zonas desocluidas muestran el quad `BACKGROUND` (`0.995`) sin deformar, generando doble contorno cuando `ratio * mv` es grande.

### 2.6. Reinicio en cascada al descartar frames en el servidor
- **Archivo:** `apps/snail-server/src/frame_host.rs` (líneas 3062–3071)
- Si un frame no se publica, `ssw.chain.clear()` borra el historial completo (`previous` y `temporal`), obligando a perder otro frame más de *priming* (`SswSkip::NoPrevious`).

---

## 3. Plan de trabajo para Claude (Priorizado)

### P0 — Crítico: Estabilidad bajo FPS muy bajos y tirones (64 W)

1. **Soporte de extrapolación multi-refresco con decaimiento (`crates/snail-ssw/src/decision.rs`):**
   - Permitir que `extrapolation_ratio` acepte ratios mayores a `1.02` hasta un límite configurable (ej. `MAX_EXTRAPOLATION_RATIO = 2.0` o `2.5`) **aplicando amortiguación/clamp** (ej. `r_effective = r.min(1.0)` o una curva suave que sature en `1.25–1.5` con decaimiento de amplitud si el frame sigue estancado) en lugar de cortar abruptamente a `Repeat(SkipReason::Ratio)` en `1.02`.
   - Añadir telemetría diferenciada para distinguir extrapolación normal (`r <= 1.02`) de extrapolación extendida/clamped (`r > 1.02`), manteniendo `SkipReason::Ratio` solo para frames verdaderamente muertos (ej. > 250–500 ms).
   - Actualizar pruebas unitarias en `crates/snail-ssw/src/decision.rs`.

2. **No marcar tirones de GPU como `window_loading` en `SswPacing` (`apps/snail-server/src/ssw_pacing.rs`):**
   - Distinguir entre *world loading* real (ej. ausencia prolongada de submits / `WaitGetPoses` > 250–500 ms o múltiples frames perdidos sin trabajo GPU) y *GPU overload* (ej. `work_ns > paced_budget` con gap de 35–150 ms).
   - Si `work_ns > paced_budget`, la ventana **debe contar como `overloaded: true`** para que `PacingController` entre y permanezca en `LockedHalf` / `LockedHalfDeep` en modo `Adaptive`.
   - Añadir test de regresión en `apps/snail-server/src/ssw_pacing.rs` simulando GPU a 64 W (gaps de 40–80 ms con `work_ns` alto).

3. **Ampliar o manejar con gracia `MAX_MOTION_SOURCE_INTERVAL_NS` (`crates/snail-protocol/src/wire.rs`, `apps/snail-server/src/ssw_send.rs`):**
   - Evaluar subir `MAX_MOTION_SOURCE_INTERVAL_NS` (ej. a `250_000_000` ns = 250 ms si es compatible con el protocolo v0.8, o en su defecto emitir un campo de confianza cero / movimiento atenuado en lugar de perder toda la cadena) y revisar que `budget_bytes_per_field(budget_kbps, interval)` no dispare `OverBudget` ni `Interval` en tirones de 100–200 ms.

### P1 — Calidad visual: Reducir distorsión en UI / texto y punteros láser

4. **Protección de bordes de alto contraste / UI estática (`crates/snail-ssw/src/estimate.rs`, `crates/snail-ssw/src/warp.rs`, `crates/snail-openxr-client/shaders/ssw_warp.vert`):**
   - Añadir filtrado de coherencia espacial / *vector-median* más estricto para bloques aislados con vector grande rodeados de bloques estáticos (`mv ≈ 0`), evitando que un puntero láser fino deforme los bloques de texto de menú adyacentes.
   - Evaluar *confidence falloff* cuando el residual es alto pero no llega a `scene_cut`: reducir `mv` efectivo o bajar `confidence` a `0` en bloques con alto error de coincidencia para que las esquinas de UI no se estiren como goma.
   - En `ssw_warp.vert` / `warp.rs`: evitar que el quad `BACKGROUND` (`0.995`) genere doble imagen dura en desoclusiones grandes (ej. clamping/feathering o relleno por vecinos cuando `ratio * length(mv)` supera `block_px`).

5. **Evitar `SCENE_CUT` falsos por movimientos rápidos en intervalos largos (`crates/snail-ssw/src/estimate.rs`):**
   - Revisar `scene_cut_relative` (`0.4`) y `scene_cut_residual` (`30.0`) cuando `source_interval_ns` es grande (> 25 ms), o permitir un modo de *soft fallback* (confianza reducida) antes de abortar toda la síntesis del frame.

### P2 — Robustez de la cadena en `frame_host.rs`

6. **Recuperación rápida de `SswChain` (`apps/snail-server/src/frame_host.rs`):**
   - Verificar cuándo `ssw.chain.clear()` es estrictamente necesario al descartar frames no publicados, para no perder frames adicionales de *priming* bajo caídas frecuentes.

---

## 4. Criterios de verificación para Claude

1. **Tests unitarios y de integración:**
   - `cargo test -p snail-ssw` (nuevos tests de `extrapolation_ratio` > 1.02, `PacingController` bajo tirones de 40–100 ms, coherencia de bloques finos sobre fondo estático).
   - `cargo test -p snail-server ssw` (tests de `ssw_pacing` y `ssw_send` con intervalos largos).
   - `cargo test -p snail-quest ssw` (tests de `SswPresenter::on_refresh` con múltiples refrescos sin frame real).
2. **Validación en escena de prueba (`ssw-lab` / `snail-ssw::testscene`):**
   - Simular caída de FPS a 15–30 FPS con UI estática + objeto fino cruzando rápido y verificar que:
     - No hay corte brusco `Synthesize -> Repeat` en el segundo refresco faltante.
     - `SswPacing` entra en `LockedHalf` sin quedar bloqueado por `window_loading`.
     - El texto estático alrededor de objetos finos en movimiento mantiene bordes limpios sin estiramiento excesivo.
