# snail-body

Estimación de cuerpo completo (FBT estimado) **sin dependencias**: a partir del
casco y los dos mandos calcula trackers virtuales (cadera, pies, rodillas,
pecho, codos) que `snail-server` publica y `snail-vrclient` expone a los
juegos como `GenericTracker`. Plan:
[`FBT_ESTIMATED_BODY_PLAN.md`](../../docs/plans/FBT_ESTIMATED_BODY_PLAN.md).

Principio: **estabilidad antes que predicción**. Todo es determinista (misma
entrada → misma salida), sin hilos ni E/S, y cada decisión discreta tiene
histéresis y tiempo mínimo.

| Módulo | Contenido |
|---|---|
| `math` | `Vec3`, `Quat`, `Transform` propios; yaw robusto que no salta al mirar arriba/abajo |
| `config` | `TrackerRole` (ids estables de cable), `TrackerSet` (3/6/8, por defecto 6), `BodyConfig` + validación |
| `skeleton` | `BodyProportions` desde la altura (tablas antropométricas) |
| `filter` | One Euro para posiciones y quats |
| `input` | `BodyInput`: casco + mandos en un instante |
| `calibration` | "De pie, recto, mirando al frente": exige 1 s quieto y con la cabeza nivelada; mide altura y orientación |
| `posture` | De pie / agachado / sentado / tumbado con histéresis, permanencia mínima y mezcla temporal |
| `pelvis` | Cuello, columna, cadera (tracker de cintura) y pecho. `TorsoYaw` separa la orientación de **apoyo** (pies; solo cambia al alinearse: cabeza asentada 1,5 s, caminando o giro > 85°) de la torsión temporal de la mirada, que vuelve a cero; las caderas giran la mitad que los hombros. `HipHinge` reconoce la bisagra de cadera (inclinarse a alcanzar algo): la cadera se queda sobre los pies y el punto de apoyo no se mueve, así no hay pasos |
| `locomotion` | Pies plantados en el mundo bajo el punto de apoyo del torso y pasos completos en arco: nunca los dos en el aire, nunca cruzados; pasos de reajuste solo de pie y con el torso quieto; pies anclados en cuclillas profundas; poses de sentado/tumbado mezcladas por los pesos de postura |
| `ik` | IK analítica de dos huesos con *soft IK* cerca de la extensión completa (sin saltos de rodilla al estirar la pierna) |
| `estimator` | `BodyEstimator`: orquesta todo, calibración en marcha, `BodyFrame` con los trackers del conjunto configurado; pie plantado con velocidad 0; pérdida de casco: mantiene 1 s con confianza decreciente y luego desconecta (si vuelve cerca antes, sigue sin recolocar); mando perdido: codo congelado respecto al pecho |
| `meta` | `MetaBody`: trackers a partir de las articulaciones del body tracking de Meta; los ejes salen del esqueleto en reposo. Plan: [`FBT_META_XR_PLAN.md`](../../docs/plans/FBT_META_XR_PLAN.md) |
| `supervisor` | `Supervisor` por tracker (port de FBT-E): detecta poses anómalas y publica en su lugar la última correcta; vuelta sin salto, perfiles Estable/Equilibrado/Rápido |
| `recording` | Formato de texto de grabaciones (`time;head;left;right`), ida y vuelta bit a bit; líneas `#!` con los eventos (ajustes, calibración, suelo, pies) que `RecordingEvent::apply` reproduce |

El banco de pruebas está en [`labs/body-lab`](../../labs/body-lab): escenarios
sintéticos, métricas de estabilidad y tiras de imágenes. Coste medido: ~1 µs
por update.

Coordenadas de SnailXR: +X derecha, +Y arriba, −Z delante, metros, quats
`[x, y, z, w]`. Yaw `0` mira a −Z y crece en sentido antihorario visto desde
arriba.
