# snail-body

Estimación de cuerpo completo (FBT estimado) **sin dependencias**: a partir del
casco y los dos mandos calcula trackers virtuales (cadera, pies, rodillas,
pecho, codos) que `snail-server` publica y `snail-vrclient` expone a los
juegos como `GenericTracker`. (Plan interno: `FBT_ESTIMATED_BODY_PLAN.md`.)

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
| `meta` | `MetaBody`: trackers a partir de las articulaciones del body tracking de Meta; los ejes salen del esqueleto en reposo. (Plan interno: `FBT_META_XR_PLAN.md`.) |
| `supervisor` | `Supervisor` por tracker (port de FBT-E): detecta poses anómalas y publica en su lugar la última correcta; vuelta sin salto, perfiles Estable/Equilibrado/Rápido |
| `recording` | Formato de texto de grabaciones (`time;head;left;right`), ida y vuelta bit a bit; líneas `#!` con los eventos (ajustes, calibración, suelo, pies) que `RecordingEvent::apply` reproduce |

El banco de pruebas de [`labs/body-lab`](../../labs/body-lab) contiene
escenarios sintéticos, métricas de estabilidad y tiras de imágenes.

## Marcha híbrida

Selecciona `GaitMode::Hybrid` antes de la primera muestra. El servidor lo
usa por defecto en el seguimiento estimado; `SNAILXR_GAIT=original` vuelve al
anterior. En el crate, el modo predeterminado sigue siendo `Original`.

El predictor remuestrea a 30 Hz el movimiento del cuello, el giro del visor
y los mandos respecto al cuerpo. Usa la estatura física para normalizar las
distancias. Una GRU de 64 unidades procesa la secuencia y su reflejo y
estima ambos tobillos, el apoyo actual y el contacto a 100 ms. Una segunda
salida reutiliza la memoria de la GRU y las 22 entradas para estimar la
orientación de la pelvis respecto al visor. La corrección se aplica de
forma gradual y respeta la separación de los pies durante el doble apoyo.

El controlador actualiza la trayectoria a la frecuencia del visor y mantiene
fijo el pie de apoyo. Al desplazarse de lado, combina la velocidad de dos
transferencias de peso sucesivas para estimar la distancia recorrida. Para
iniciar la marcha en el sitio usa el balanceo y la inversión del movimiento
de los brazos. Cuando faltan los mandos puede omitir el primer paso hasta
identificar el ritmo. Las manos sin seguimiento fiable se pueden excluir
con `update_with_motion`.

La red ha visto sobre todo gente que camina hacia delante: de lado, en
diagonal o hacia atrás deciden las reglas de `dynamic`. Al quedarse quieto, un
pie que quedó junto al otro, girado o lejos vuelve a su sitio.

`locomotion/roll.rs` da forma al paso en todos los modos menos `Original`: el
talón sube sobre la punta antes de despegar, el pie pasa bajo y pisa de talón.
Mientras rueda no se publica como plantado.

`seat` inclina el tronco sobre los pies al sentarse y al levantarse, y ancla la
cadera al asiento: apoyarse en la mesa o mirar a un lado no la mueve.

Los pesos cuantizados de `src/locomotion/contact.bin` y
`src/locomotion/pelvis.bin` se integran en el ejecutable. Se entrenaron
fuera del proyecto con 265 secuencias de 25 sujetos
de la [base de movimiento de Carnegie Mellon University en formato BVH](https://github.com/una-dinosauria/cmu-mocap/tree/09a07f54f3bbb58797325f009282d0b2048a2871),
convertidas por Bruce Hahne. Los contactos de referencia se dedujeron del
movimiento de los tobillos. La predicción es aproximada, especialmente en
giros rápidos, pasos cortos y gestos independientes de las manos.

Para un visor de avatares que gestione la escala, `BodyFrame::for_avatar`
proyecta los trackers a una estatura de 0,80 a 2,20 m con el suelo como
referencia fija. Aplica la misma escala al casco y los mandos. SteamVR
recibe los datos físicos y el juego se encarga de la escala del avatar.

Coordenadas de SnailXR: +X derecha, +Y arriba, −Z delante, metros, quats
`[x, y, z, w]`. Yaw `0` mira a −Z y crece en sentido antihorario visto desde
arriba.
